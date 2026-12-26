import asyncio
import base64
import json
import os
import plistlib
import signal
import sys
import tempfile
import zipfile
import zlib
from pathlib import Path

ROOT = "/Library/Caches/VanaPreview/"
BUNDLE = "computer.cycling.vana"
BLOCK = 16 * 1024


# A plan outgrows zlib's history window. Compress each block against the
# corresponding bytes of the preceding request, which the USB host already has.
def encode(packet, previous):
    blocks = []
    for offset in range(0, len(packet), BLOCK):
        end = offset + BLOCK
        stream = zlib.compressobj(zdict=previous[offset:end])
        blocks.append(base64.b64encode(stream.compress(packet[offset:end]) + stream.flush()))
    return b" ".join(blocks) + b"\n"


def decode(line, previous):
    packet = bytearray()
    for block in line.split():
        offset = len(packet)
        stream = zlib.decompressobj(zdict=previous[offset:offset + BLOCK])
        packet.extend(stream.decompress(base64.b64decode(block)))
        if not stream.eof:
            raise ValueError("Incomplete USB request")
    return bytes(packet)


def dev_bundle(info):
    bundle = info.get("CFBundleIdentifier", "")
    return info.get("CFBundleDisplayName") == "VANA Dev" and bundle.endswith("." + BUNDLE)


async def install(phone):
    from pymobiledevice3.services.installation_proxy import InstallationProxyService
    from pymobiledevice3.remote.rsd_tunnel import PreferredRsdTunnel
    from pymobiledevice3.services.dvt.instruments.dvt_provider import DvtProvider
    from pymobiledevice3.services.dvt.instruments.process_control import ProcessControl

    with tempfile.TemporaryDirectory() as tmp:
        ipa = Path(tmp) / "VANA-Dev.ipa"
        ipa.write_bytes(sys.stdin.buffer.read())
        with zipfile.ZipFile(ipa) as package:
            info = plistlib.loads(package.read("Payload/VANA.app/Info.plist"))
        bundle = info["CFBundleIdentifier"]
        if not info.get("VanaPreviewBuild") or not dev_bundle(info):
            sys.exit("Expected a separate xtool-signed VANA Dev application.")

        query = {"BundleIDs": [bundle], "ReturnAttributes": ["CFBundleDisplayName", "CFBundleVersion"]}
        async with InstallationProxyService(phone) as apps:
            current = await apps.lookup(query)
            if bundle in current and current[bundle].get("CFBundleDisplayName") != "VANA Dev":
                sys.exit("Another application already uses the VANA Dev identifier.")
        async with PreferredRsdTunnel(serial=phone.udid, autopair=False) as rsd, DvtProvider(rsd) as dvt:
            async with ProcessControl(dvt) as control:
                # iOS defers an upgrade while the old app is in the foreground.
                pid = await control.process_identifier_for_bundle_identifier(bundle)
                if pid:
                    await control.signal(pid, signal.SIGTERM)
                async with InstallationProxyService(phone) as apps:
                    await apps.install_from_local(ipa)
                    installed = await apps.lookup(query)
                if installed.get(bundle, {}).get("CFBundleVersion") != info["CFBundleVersion"]:
                    sys.exit("The iPhone did not report the expected VANA Dev version.")
                await control.launch(bundle)
                print("Installed and launched VANA Dev", info["CFBundleVersion"])


async def send(files, packet):
    from pymobiledevice3.exceptions import AfcFileNotFoundError

    request = plistlib.loads(packet)
    await files.set_file_contents(ROOT + "pending", packet)
    # AFC stats before it reads. Discard the old file before the app can
    # replace it with a differently sized reply between those operations.
    await files.rm_single(ROOT + "reply", force=True)
    await files.rename(ROOT + "pending", ROOT + "request")
    try:
        async with asyncio.timeout(8):
            while True:
                try:
                    reply = json.loads(await files.get_file_contents(ROOT + "reply"))
                    if reply["id"] == request["id"]:
                        return reply
                except AfcFileNotFoundError:
                    pass
                await asyncio.sleep(.01)
    except TimeoutError:
        sys.exit("No reply. Unlock the iPhone and open VANA Dev.")


async def main():
    from pymobiledevice3.lockdown import create_using_usbmux
    from pymobiledevice3.services.house_arrest import HouseArrestService
    from pymobiledevice3.services.installation_proxy import InstallationProxyService
    from pymobiledevice3.usbmux import list_devices

    if os.environ.get("USBMUXD_SOCKET_ADDRESS", "").startswith("UNIX:"):
        os.environ["USBMUXD_SOCKET_ADDRESS"] = os.environ["USBMUXD_SOCKET_ADDRESS"][5:]
    phones = [device for device in await list_devices() if device.is_usb]
    if len(phones) != 1:
        sys.exit("Connect exactly one paired iPhone by USB.")
    async with await create_using_usbmux(serial=phones[0].serial, connection_type="USB") as phone:
        if sys.argv[1:] == ["install"]:
            return await install(phone)
        async with InstallationProxyService(phone) as apps:
            installed = await apps.browse({"ApplicationType": "User"},
                                          attributes=["CFBundleDisplayName", "CFBundleIdentifier"])
        bundles = [app["CFBundleIdentifier"] for app in installed if dev_bundle(app)]
        if len(bundles) != 1:
            sys.exit("Install one VANA Dev build on the connected iPhone.")
        async with await HouseArrestService.create(phone, bundles[0]) as files:
            if not await files.exists(ROOT):
                sys.exit("Open VANA Dev on the iPhone before starting preview.")
            print("ready", flush=True)
            packet = b""
            for line in sys.stdin.buffer:
                packet = decode(line, packet)
                print(json.dumps(await send(files, packet)), flush=True)


if __name__ == "__main__":
    asyncio.run(main())
