import hashlib
import json
import re
import subprocess
import tempfile
from pathlib import Path

from .native import RECORD, checked_record, sha

EXACT = Path(__file__).resolve().parents[1] / "exact"
ASSETS = ("hello.plan", "vectors.bin")
EVOLUTION_JSON = json.dumps({
    "collections": {},
    "byte_store": {"min_reader_version": 1, "written_version": 1},
    "game_save": None,
}, separators=(",", ":")).encode()


class ReleaseError(RuntimeError):
    pass


def _find_checkout_root():
    return next((path for path in Path(__file__).resolve().parents if (path / ".git").exists()), None)


def _check_keys(keys, sequence, output):
    checkout = _find_checkout_root()
    if checkout and any(p.is_relative_to(checkout) for p in (keys.absolute(), keys.resolve())):
        raise ValueError("Keep the release keys outside the checkout")
    if output.resolve().is_relative_to(keys.resolve()):
        raise ValueError("Keep public output separate from the release keys")
    for name in ("targets.pk8", "timestamp.pk8", "sequence"):
        if not (keys / name).is_file():
            raise FileNotFoundError(f"Missing release key file {keys / name}")
    last = int((keys / "sequence").read_text())
    if type(sequence) is not int or sequence <= max(0, last):
        raise ValueError(f"Use a sequence greater than the last signed sequence {last}")


def _entry(data):
    return {"sha256": list(hashlib.sha256(data).digest()), "bytes": len(data)}


def _baseline(baseline):
    app = baseline / "VANA.app"
    record, receipt = checked_record(baseline)
    links = json.loads(record)
    if links["version"] != 2 or links["target"] != "ios-arm64":
        raise ValueError("Expected an Exact v2 ios-arm64 build record")
    if links["executable_sha256"] != sha((app / "VANA").read_bytes()):
        raise ValueError(f"VANA.app/VANA does not match {RECORD}")
    raw = (app / "delivery.json").read_bytes()
    if links["bootstrap_sha256"] != sha(raw):
        raise ValueError(f"VANA.app/delivery.json does not match {RECORD}")
    config = json.loads(raw)
    if (config["target"] != "ios-arm64" or config["schema_version"] != 1
            or config.get("min_schema_version") not in (None, 1)):
        raise ValueError("Expected a VANA iOS schema 1 bootstrap")
    json.loads((app / "ExactModules.json").read_bytes())
    embedded = {name: (app / name).read_bytes() for name in ASSETS}
    receipt_assets = json.loads((app / "delivery-assets.json").read_bytes())
    if receipt_assets != {k: _entry(v) for k, v in embedded.items()}:
        raise ValueError("Embedded files do not match delivery-assets.json")
    return config, embedded, f"{receipt}:{app / 'VANA'}"


def _prepare(folder, config, assets):
    files = {"evolution.json": EVOLUTION_JSON, **assets}
    blobs = folder / "blobs"
    blobs.mkdir(parents=True)
    for data in files.values():
        (blobs / sha(data)).write_bytes(data)
    manifest = {
        "target": config["target"],
        "runtime_abi": config["runtime_abi"],
        "plan_format": config["plan_format"],
        "grants": sorted(config.get("grants", [])),
        "linked_capabilities": sorted(config.get("linked_capabilities", [])),
        "schema": {"min_read": 1, "max_read": 1, "writes": 1},
        "assets": {name: _entry(data) for name, data in files.items()},
    }
    path = folder / "manifest.json"
    path.write_text(json.dumps(manifest, separators=(",", ":"), sort_keys=True))
    return path


def _run(*args):
    proc = subprocess.run([EXACT, *args, "--json"], capture_output=True, text=True)
    try:
        envelope = json.loads(proc.stdout)
    except ValueError as error:
        raise ReleaseError(proc.stderr.strip() or "Invalid Exact receipt") from error
    if proc.returncode or envelope.get("verdict") != "pass":
        findings = [f"{f['id']}: {f['message']}" for f in envelope.get("findings", [])]
        raise ReleaseError("\n".join(findings) or envelope.get("text") or f"Exact {args[0]} failed")
    return envelope.get("result") or {}


def _push(action, *args):
    result = _run("push", action, *args)
    if (result.get("ios_expressions", {}).get("status") != "checked"
            or result.get("ios_styles", {}).get("status") != "partial"
            or result.get("ios_kinds", {"status": "checked"}).get("status") != "checked"):
        raise ReleaseError("Exact did not verify compatibility with the archived iOS build")
    return result


def stage(baseline, candidate, output, keys, sequence, commit, recovery=None):
    if output.exists() or output.is_symlink():
        raise FileExistsError(f"Output directory already exists: {output}")
    if not re.fullmatch(r"[a-zA-Z0-9._/:-]{1,128}", commit):
        raise ValueError("Invalid commit identifier")
    _check_keys(keys, sequence, output)
    config, embedded, build = _baseline(baseline)
    files = {name: (candidate / name).read_bytes() for name in ASSETS}
    if recovery is None and files != embedded:
        raise ValueError("The initial recovery release must match embedded files")
    if ("host.ios.v1.vectors" not in config.get("linked_capabilities", [])
            and files["vectors.bin"] != embedded["vectors.bin"]):
        raise ValueError("The iOS build lacks host.ios.v1.vectors")

    bootstrap = baseline / "VANA.app/delivery.json"
    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        folder = Path(tmp) / "next"
        manifest = _prepare(folder, config, files)
        digest = sha(manifest.read_bytes())
        signed = folder / "update.json"
        sign = ("sign", manifest, "--keys", keys, "--bootstrap", bootstrap,
                "--sha256", digest, "--sequence", str(sequence), "--commit", commit)
        # Exact requires a signed predecessor, including for the very first comparison.
        if recovery is None:
            _run(*sign)
        compare = ("--ios-build", build, "--bootstrap", bootstrap, "--recovery", recovery or signed)
        check = _push("--check", *compare, "--candidate", manifest)
        if check.get("manifest_sha256") != digest:
            raise ReleaseError("Exact checked a different manifest")
        if recovery is not None:
            prior = check["recovery"]["sequence"]
            if sequence <= prior:
                raise ValueError(f"Sequence must advance past recovery sequence {prior}")
            _run(*sign)
            folder = Path(tmp) / "staged"
            staged = _push("--stage", *compare, "--candidate", signed,
                           "--expect", check["comparison"], "--out", folder)
            if (staged.get("state") != "staged" or staged["comparison"] != check["comparison"]
                    or staged["release"]["sequence"] != sequence):
                raise ReleaseError("Exact staged a different release")
            signed = folder / "candidate.json"

        feed = Path(tmp) / "feed"
        feed.mkdir()
        (folder / "blobs").rename(feed / "blobs")
        signed.rename(feed / "update.json")
        feed.rename(output)
