import contextlib
import json
import plistlib
import secrets
import shlex
import subprocess
import time
from pathlib import Path

from . import native
from .phone import encode


def command(host, *args):
    script = Path(__file__).with_name("phone.py").read_text()
    relay = ["uv", "run", "--quiet", "--no-project", "--python", "3.12",
             "--with", "pymobiledevice3==11.84.0", "python", "-u", "-c", script, *args]
    if host:
        return ["ssh", "-T", "-o", "BatchMode=yes", "--", host, shlex.join(relay)]
    return relay


@contextlib.contextmanager
def phone(host):
    with subprocess.Popen(command(host), stdin=subprocess.PIPE, stdout=subprocess.PIPE) as process:
        if process.stdout.readline() != b"ready\n":
            raise SystemExit("VANA Dev USB connection failed.")
        try:
            yield Connection(process)
        finally:
            process.stdin.close()


class Connection:
    def __init__(self, process):
        self.process = process
        self.previous = b""

    def send(self, baseline, **payload):
        info = plistlib.loads((baseline / "VANA.app/Info.plist").read_bytes())
        if "VanaPreviewBuild" not in info:
            raise ValueError("USB preview requires the archive from bun run ios --dev.")
        request = dict(payload, id=secrets.token_hex(8), build=info["VanaPreviewBuild"])
        packet = plistlib.dumps(request, fmt=plistlib.FMT_BINARY)
        self.process.stdin.write(encode(packet, self.previous))
        self.previous = packet
        self.process.stdin.flush()
        line = self.process.stdout.readline()
        if not line:
            raise SystemExit("VANA Dev disconnected.")
        reply = json.loads(line)
        if reply.get("id") != request["id"]:
            raise SystemExit("Unexpected VANA Dev response.")
        if reply.get("error"):
            raise ValueError(reply["error"])
        return json.loads(reply.get("delivery", "{}"))


def edits():
    previous = None
    while True:
        try:
            current = native.digest(native.contract_files())
        except FileNotFoundError:
            continue
        if current != previous:
            previous = current
            yield time.monotonic()
        time.sleep(.04)
