import io
import json
import os
import plistlib
import tempfile
import unittest
import zipfile
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from . import install, native, phone, preview


class PreviewTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(temp.name)

    def test_translation_changes_the_plan_but_not_the_native_host(self):
        Path("strings").mkdir()
        table = Path("strings/en.json")
        table.write_text('{"label":"Off"}')
        first = native.digest(native.contract_files())
        build = native.native_digest(True)
        table.write_text('{"label":"On"}')
        os.utime(table, (1, 1))
        self.assertNotEqual(first, native.digest(native.contract_files()))
        self.assertEqual(build, native.native_digest(True))
        Path("app.test.contract").write_text("scenario")
        self.assertNotIn(Path("app.test.contract"), native.contract_files())
        Path("modules/vana").mkdir(parents=True)
        Path("modules/vana/module.contract").write_text("module")
        self.assertNotEqual(build, native.native_digest(True))

    def test_reader_source_only_invalidates_the_dev_archive(self):
        prod = native.native_digest(False)
        dev = native.native_digest(True)
        Path("updates").mkdir()
        Path("updates/Preview.swift").write_text("changed")
        self.assertEqual(prod, native.native_digest(False))
        self.assertNotEqual(dev, native.native_digest(True))

    def test_linked_checkouts_keep_their_selected_install_until_they_reconnect(self):
        app = native.DEV / "VANA.app"
        app.mkdir(parents=True)
        info = app / "Info.plist"
        with patch.object(native, "cache_dir", return_value=Path("cache")):
            self.assertEqual(native.installed(), native.DEV)
            info.write_bytes(b"first")
            native.remember_install()
            first = native.installed()
            info.write_bytes(b"second")
            self.assertEqual(native.installed(), first)
            native.remember_install()
            native.remember_install()
            self.assertEqual((first / "VANA.app/Info.plist").read_bytes(), b"first")
            self.assertEqual((native.installed() / "VANA.app/Info.plist").read_bytes(), b"second")
        with patch.object(native, "cache_dir", return_value=None):
            self.assertEqual(native.installed(), native.DEV)

    def test_build_failure_cleans_bootstrap_and_leaves_existing_files_alone(self):
        path = Path("public.json")
        target = Path("delivery.json")
        with self.assertRaises(FileNotFoundError), native.bootstrap(path):
            self.fail()
        self.assertFalse(target.exists())
        path.write_text("public")
        with self.assertRaises(RuntimeError), native.bootstrap(path):
            self.assertEqual(target.read_text(), "public")
            raise RuntimeError("interrupted build")
        self.assertFalse(target.exists())
        target.write_text("existing")
        with self.assertRaises(ValueError), native.bootstrap(path):
            self.fail()
        self.assertEqual(target.read_text(), "existing")

    def test_archived_executable_matches_the_ipa_and_bootstrap(self):
        ipa = Path("app.ipa")
        with zipfile.ZipFile(ipa, "w") as archive:
            for name in ("VANA", "delivery.json", "delivery-assets.json", "hello.plan",
                         "vectors.bin", "Info.plist", "ExactModules.json"):
                archive.writestr("Payload/VANA.app/" + name, name.encode())
        record = Path(native.RECORD)
        record.write_text(json.dumps({"bootstrap_sha256": native.sha(b"delivery.json")}))
        native.archive(ipa, Path("."), native.DEV, "original")
        evidence = (native.DEV / native.RECORD).read_bytes()
        self.assertEqual(json.loads(evidence)["executable_sha256"], native.sha(b"VANA"))
        self.assertEqual((native.DEV / "record.sha256").read_text(), native.sha(evidence))
        record.write_text('{"bootstrap_sha256":"different"}')
        with self.assertRaises(ValueError):
            native.archive(ipa, Path("."), native.DEV, "changed")
        self.assertEqual((native.DEV / "native.sha256").read_text(), "original")

    def test_usb_refuses_stale_reply_and_carries_only_the_candidate(self):
        app = native.DEV / "VANA.app"
        app.mkdir(parents=True)
        (app / "Info.plist").write_bytes(plistlib.dumps({"VanaPreviewBuild": "native"}))
        reply = json.dumps({"id": "stale", "delivery": "{}"}).encode()
        relay = SimpleNamespace()
        relay.stdin, relay.stdout = io.BytesIO(), io.BytesIO(reply)
        with self.assertRaisesRegex(SystemExit, "Unexpected"):
            preview.Connection(relay).send(native.DEV, plan=b"plan", vectors=b"icons")
        wire = phone.decode(relay.stdin.getvalue(), b"")
        body = plistlib.loads(wire)
        self.assertTrue(body.pop("id"))
        self.assertEqual(body, {"build": "native", "plan": b"plan", "vectors": b"icons"})

    def test_wire_round_trips_growing_and_shrinking_plans(self):
        plan = os.urandom(phone.BLOCK * 3)
        previous = b""
        for data in (plan, b"edit" + plan, plan[32:], b"small", plan):
            wire = phone.encode(data, previous)
            self.assertEqual(phone.decode(wire, previous), data)
            if data.startswith(b"edit"):
                self.assertLess(len(wire), phone.BLOCK)
            previous = data
        with self.assertRaises(ValueError):
            phone.decode(wire[:-5], b"small")

    def test_install_requires_matching_development_project_and_distinct_bundle(self):
        dev = {"CFBundleDisplayName": "VANA Dev", "VanaPreviewBuild": "dev",
               "CFBundleVersion": "3", "CFBundleIdentifier": "test." + phone.BUNDLE}
        self.assertTrue(phone.dev_bundle(dev))
        self.assertFalse(phone.dev_bundle(dict(dev, CFBundleIdentifier=phone.BUNDLE)))
        self.assertFalse(phone.dev_bundle(dict(dev, CFBundleDisplayName="VANA")))
        install.check_build(dev, dev)
        for changes in ({"CFBundleVersion": "2"}, {"VanaPreviewBuild": "other"},
                        {"CFBundleDisplayName": "VANA"}):
            with self.assertRaises(ValueError):
                install.check_build(dict(dev, **changes), dev)
