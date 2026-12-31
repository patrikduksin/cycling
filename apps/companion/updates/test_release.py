from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest

from . import native, release

VANA_NATIVE = Path(os.environ.get("VANA_NATIVE", native.DEV / "VANA.app"))

FORMAT_DIGEST = 0xD8E2AAE1AD5DA887
KERNEL_SCHEMA_DIGEST = 0x226B49505AA80B8F
NO_VECTORS = struct.pack("<I", 0)
MINIMAL_KINDS = ["table.stack_members", "table.stacks"]


def _minimal_plan(text: str) -> bytes:
    app_id = b"computer.cycling.vana"
    value = text.encode("utf-8")
    header_mask, string_pool = 0, 1
    buf = struct.pack("<4sIQQ", b"EXPL", 7, FORMAT_DIGEST, KERNEL_SCHEMA_DIGEST)
    buf += struct.pack("<I", len(app_id)) + app_id
    buf += struct.pack("<BBII", header_mask, string_pool, 1, len(value)) + value
    # Eight builtin generic font stacks (table 4: stacks, table 5: stack_members).
    buf += struct.pack("<B", 2)
    buf += struct.pack("<II", (4 << 24) | 8, (5 << 24) | 8)
    for i in range(8):
        buf += struct.pack("<II", i, 1)
    for i in range(8):
        buf += struct.pack("<BI", i + 1, 0xFFFFFFFF)
    return buf


def _blob_entry(data: bytes) -> dict[str, object]:
    return {"sha256": list(hashlib.sha256(data).digest()), "bytes": len(data)}


def make_keys(folder, *, capabilities=(), grants=()):
    folder.mkdir(parents=True, exist_ok=True)
    config = folder / "config.json"
    config.write_text(json.dumps({
        "domain": "computer.cycling.vana", "channel": "preview",
        "target": "ios-arm64", "runtime_abi": 1, "plan_format": 7, "schema_version": 1,
        "origin": "http://127.0.0.1:19283/update.json",
        "grants": grants, "linked_capabilities": capabilities,
    }))
    keys = folder / "keys"
    subprocess.run([release.EXACT, "keys", config, "--out", keys, "--json"],
                   stdout=subprocess.DEVNULL, check=True)
    return keys


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.baseline = self.root / "archive"
        self.app = self.baseline / "VANA.app"
        self.app.mkdir(parents=True)
        self.candidate = self.root / "next"
        self.candidate.mkdir()
        self.original = _minimal_plan("initial")
        self.changed = _minimal_plan("updated")

    def archive(self, *, capabilities=(), grants=(), links=None):
        keys = make_keys(self.root, capabilities=capabilities, grants=grants)
        self.keys = keys / "release"
        bootstrap = (keys / "delivery.json").read_bytes()
        files = {"hello.plan": self.original, "vectors.bin": NO_VECTORS}
        for name, data in files.items():
            (self.app / name).write_bytes(data)
        (self.app / "delivery.json").write_bytes(bootstrap)
        (self.app / "VANA").write_bytes(b"unsigned")
        (self.app / "ExactModules.json").write_text('{"modules":[]}')
        assets = {k: _blob_entry(v) for k, v in files.items()}
        (self.app / "delivery-assets.json").write_text(json.dumps(assets))
        if links is None:
            links = {"bodies": [], "styles": [], "native_controls": True, "kinds": MINIMAL_KINDS}
        record = json.dumps({
            "version": 2, "target": "ios-arm64", "links": links,
            "executable_sha256": native.sha(b"unsigned"),
            "bootstrap_sha256": native.sha(bootstrap),
        }).encode()
        (self.baseline / native.RECORD).write_bytes(record)
        (self.baseline / "record.sha256").write_text(native.sha(record))

    def stage(self, seq, plan, previous=None, vectors=NO_VECTORS):
        (self.candidate / "hello.plan").write_bytes(plan)
        (self.candidate / "vectors.bin").write_bytes(vectors)
        out = self.root / f"feed-{seq}"
        release.stage(self.baseline, self.candidate, out, self.keys, seq, f"rev-{seq}", previous)
        self.assertEqual(sorted(p.name for p in out.iterdir()), ["blobs", "update.json"])
        update = out / "update.json"
        data = json.loads(update.read_bytes())
        self.assertIn(f"sequence {seq}\n", data["targets"])
        self.assertIn(f"commit rev-{seq}\n", data["targets"])
        self.assertTrue(data["timestamp"])
        blobs = {p.name: p.read_bytes() for p in (out / "blobs").iterdir()}
        self.assertEqual(blobs, {native.sha(b): b for b in (plan, vectors, release.EVOLUTION_JSON)})
        self.assertEqual(int((self.keys / "sequence").read_text()), seq)
        return update

    def test_publishes_chain_and_restores_original_with_higher_sequence(self):
        caps = ["exact.module.v1." + "a" * 64]
        self.archive(grants=["camera"], capabilities=caps)
        first = self.stage(1, self.original)
        second = self.stage(2, self.changed, first)
        third = self.stage(3, self.original, second)
        original = json.loads(first.read_bytes())["manifest"]
        self.assertEqual(original, json.loads(third.read_bytes())["manifest"])
        self.assertNotEqual(original, json.loads(second.read_bytes())["manifest"])
        manifest = json.loads(original)
        self.assertEqual(manifest["grants"], ["camera"])
        self.assertEqual(manifest["linked_capabilities"], caps)
        self.assertEqual(manifest["schema"], {"min_read": 1, "max_read": 1, "writes": 1})

    def test_initial_snapshot_matches_embedded(self):
        self.archive()
        with self.assertRaisesRegex(ValueError, "match embedded"):
            self.stage(1, self.changed)
        self.assertEqual(int((self.keys / "sequence").read_text()), 0)

    def test_tampered_archives_do_not_advance_signer(self):
        self.archive()
        for path in (self.app / "VANA", self.app / "delivery.json", self.app / "hello.plan",
                     self.app / "vectors.bin", self.baseline / native.RECORD):
            with self.subTest(path=path):
                data = path.read_bytes()
                path.write_bytes(data + b" ")
                with self.assertRaises(ValueError):
                    self.stage(1, self.original)
                self.assertEqual(int((self.keys / "sequence").read_text()), 0)
                path.write_bytes(data)

    def test_private_keys_stay_outside_checkout_and_public_feed(self):
        self.archive()
        with self.assertRaisesRegex(ValueError, "outside the checkout"):
            release.stage(self.baseline, self.app, self.root / "feed", Path.cwd(), 1, "rev")
        with self.assertRaisesRegex(ValueError, "separate"):
            release.stage(self.baseline, self.app, self.keys / "feed", self.keys, 1, "rev")

    def test_fresh_output_and_advancing_sequence(self):
        self.archive()
        first = self.stage(1, self.original)
        with self.assertRaises(FileExistsError):
            self.stage(1, self.changed, first)
        with self.assertRaisesRegex(ValueError, "sequence 1"):
            release.stage(self.baseline, self.app, self.root / "duplicate", self.keys, 1, "rev", first)

    def test_recovers_safely_if_local_key_counter_is_outdated(self):
        self.archive()
        previous = self.stage(5, self.original)
        (self.keys / "sequence").write_text("1")
        with self.assertRaisesRegex(ValueError, "recovery sequence 5"):
            self.stage(3, self.changed, previous)
        self.assertEqual(int((self.keys / "sequence").read_text()), 1)

    def test_wrong_keys(self):
        self.archive()
        self.keys = make_keys(self.root / "different") / "release"
        with self.assertRaises(release.ReleaseError):
            self.stage(1, self.original)
        self.assertFalse((self.root / "feed-1").exists())

    def test_refuses_new_drawing_capability(self):
        self.archive()
        first = self.stage(1, self.original)
        with self.assertRaisesRegex(ValueError, "host.ios.v1.vectors"):
            self.stage(2, self.changed, first, b"other")

    def test_refuses_invalid_plan_before_signing(self):
        self.archive()
        first = self.stage(1, self.original)
        with self.assertRaisesRegex(release.ReleaseError, "Cannot read hello.plan"):
            self.stage(2, b"invalid", first)
        self.assertEqual(int((self.keys / "sequence").read_text()), 1)

    def test_refuses_tampered_recovery_before_signing(self):
        self.archive()
        first = self.stage(1, self.original)
        first.write_text(first.read_text().replace("rev-1", "rev-2"))
        with self.assertRaises(release.ReleaseError):
            self.stage(2, self.changed, first)
        self.assertEqual(int((self.keys / "sequence").read_text()), 1)

    def test_open_evaluator_checks_linked_kinds(self):
        self.archive(links={"bodies": [], "styles": [], "native_controls": True,
                            "any_expression": {"instructions": [], "kinds": MINIMAL_KINDS}})
        first = self.stage(1, self.original)
        self.stage(2, self.changed, first)

    @unittest.skipUnless(VANA_NATIVE.exists(), "run bun run ios --dev for the VANA archive")
    def test_real_vana_requires_matching_vectors(self):
        config = json.loads((VANA_NATIVE / "delivery.json").read_bytes())
        # Exact checks the linked expressions before checking the vector catalogue.
        links = json.loads((VANA_NATIVE.parent / native.RECORD).read_bytes())["links"]
        self.archive(grants=config["grants"], capabilities=config["linked_capabilities"], links=links)
        first = self.stage(1, self.original)
        plan = (VANA_NATIVE / "hello.plan").read_bytes()
        with self.assertRaisesRegex(release.ReleaseError, "vectors.bin"):
            self.stage(2, plan, first)
        self.assertEqual(int((self.keys / "sequence").read_text()), 1)

    @unittest.skipUnless(VANA_NATIVE.exists(), "run bun run ios --dev for the VANA archive")
    def test_real_vana_requires_linked_expressions(self):
        config = json.loads((VANA_NATIVE / "delivery.json").read_bytes())
        self.archive(grants=config["grants"], capabilities=config["linked_capabilities"])
        first = self.stage(1, self.original)
        plan = (VANA_NATIVE / "hello.plan").read_bytes()
        with self.assertRaisesRegex(release.ReleaseError, "body-unlinked|value-unlinked"):
            self.stage(2, plan, first, (VANA_NATIVE / "vectors.bin").read_bytes())
        self.assertEqual(int((self.keys / "sequence").read_text()), 1)
