#!/usr/bin/env python3
"""Replay synthetic rides through Blood and compare each FIT export with Rust."""

import json
import random
import struct
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from tempfile import TemporaryDirectory

CASES = 1000


def trace(seed):
    rng = random.Random(seed)
    commands = ["0 UTC 1700000000000", "0 AUTO OFF", "0 WHEEL 8540", "0 ACT", "10 TICK"]
    t = 10
    for cycle in range(rng.randint(1, 4)):
        for _ in range(rng.randint(2, 20)):
            t += rng.choice([0, 1, 7, 10, 90, 111, 270, 500, 999, 1000, 1001, 4432])
            cmd = rng.choice([
                "WHEEL 0", "WHEEL 8540", "LOST", "GPS 9000", "WHEEL ?", "BACK",
                "MOVE", "TICK", "SHOW", "WHEEL 6100", f"WHEEL {rng.randint(0, 20000)}",
            ])
            commands.append(f"{t} {cmd}")
        t += rng.randrange(10, 400)
        commands.extend([f"{t} ACT", f"{t} SHOW"])
        if cycle == 3 or not rng.randint(0, 3):
            break
        t += rng.randrange(50, 600)
        commands.append(f"{t} ACT")
    if commands[-1].endswith(" ACT"):
        t += rng.randrange(50, 500)
        commands.extend([f"{t} ACT", f"{t} SHOW"])
    commands.extend([f"{t+200} BOOT", f"{t+200} SHOW", f"{t+400} BACK", f"{t+600} ACT"])
    return "\n".join(commands) + "\n"


def journal_totals(raw):
    last = distance = samples = 0
    speed = None
    has_speed = False

    def advance(now):
        nonlocal last, distance
        distance += (speed or 0) * min(3000, now - last) // 1000
        last = now

    for pos in range(0, len(raw), 256):
        block = raw[pos:pos + 256]
        if len(block) != 256 or block[:5] != b"RIDE\x02":
            raise ValueError(f"invalid ride block at byte {pos}")
        kind, count = block[5:7]
        end, = struct.unpack_from("<Q", block, 16)
        if kind in (1, 4):
            speed = None
            last = end
        elif kind == 2:
            for i in range(count):
                base = 32 + 48 * i
                now, = struct.unpack_from("<Q", block, base)
                speed = None
                if block[base + 16] & 64:
                    speed, = struct.unpack_from("<I", block, base + 40)
                    has_speed = True
                advance(now)
                samples += 1
        elif kind in (3, 5, 6, 7):
            advance(end)
            speed = None
        if last != end:
            raise ValueError(f"block at byte {pos} ends at {end} ms, decoded {last} ms")
    return last, distance, samples, has_speed


def fit_messages(data):
    if data[8:12] != b".FIT" or data[0] + int.from_bytes(data[4:8], "little") + 2 != len(data):
        raise ValueError("invalid FIT header or size")
    at = data[0]
    definitions = {}
    while at < len(data) - 2:
        code = data[at]
        at += 1
        if code & 64:
            if data[at:at + 2] != b"\0\0":
                raise ValueError(f"expected little-endian FIT definition at byte {at}")
            message, count = struct.unpack_from("<HB", data, at + 2)
            at += 5
            fields = list(struct.iter_unpack("BBx", data[at:at + 3 * count]))
            at += 3 * count
            definitions[code & 15] = message, fields
            continue
        message, fields = definitions[code]
        record = {}
        for field, size in fields:
            record[field] = int.from_bytes(data[at:at + size], "little")
            at += size
        yield message, record
    if at != len(data) - 2:
        raise ValueError("FIT message crosses end of data")


def verify(sim, ride_fit, commands, directory):
    fit = directory / "blood.fit"
    raw = directory / "ride"
    output = subprocess.check_output(
        [sim, "-", "--fit", fit, "--save", raw], input=commands, text=True
    )
    rows = [json.loads(line) for line in output.splitlines()[-3:]]
    totals = [(r["active_ms"], r["distance_mm"], r["laps"]) for r in rows]
    ms, mm, samples, has_speed = journal_totals(raw.read_bytes())
    if len(rows) != 3 or len(set(totals)) != 1 or totals[0][:2] != (ms, mm):
        raise ValueError(f"before boot, after boot, saved (ms, mm, laps) {totals}, journal {(ms, mm)}")

    data = fit.read_bytes()
    events = []
    sessions = []
    for message, record in fit_messages(data):
        if message == 21:
            events.append(record[1])
        elif message == 18:
            sessions.append((record[8], record[9]))
    expected = (ms, mm // 10 if has_speed else 0xFFFFFFFF)
    if sessions != [expected]:
        raise ValueError(f"FIT sessions (ms, cm) {sessions}, expected {[expected]}")
    if not events or events != [0, 4] * (len(events) // 2):
        raise ValueError(f"expected FIT timer start/stop pairs, got {events}")

    subprocess.run(
        [ride_fit, raw, directory, "--product", "VANA C606", "--fit-product", "606"],
        check=True, stdout=subprocess.DEVNULL,
    )
    reference = (directory / "ride-1.fit").read_bytes()
    if data != reference:
        for offset, (blood, rust) in enumerate(zip(data, reference)):
            if blood != rust:
                break
        else:
            offset = min(len(data), len(reference))
        raise ValueError(
            f"FIT differs at byte {offset}, Blood ({len(data)} bytes) {data[offset:offset+8].hex()}, "
            f"Rust ({len(reference)} bytes) {reference[offset:offset+8].hex()}"
        )
    return samples


def main(sim, ride_fit):
    def replay(seed):
        commands = trace(seed)
        try:
            with TemporaryDirectory() as directory:
                return verify(sim, ride_fit, commands, Path(directory))
        except Exception as error:
            error.add_note(f"seed {seed}, simulator input follows\n{commands}")
            raise

    with ThreadPoolExecutor(max_workers=4) as pool:
        samples = sum(pool.map(replay, range(CASES)))
    print(f"Verified {CASES} rides, {samples} samples")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("usage: verify-rides.py SIM RIDE-FIT")
    main(*sys.argv[1:])
