#!/usr/bin/env python3
"""Deterministic converter from VANA's licensed Nunito 4-bit faces
(`packages/firmware/shell/src/rendering/font/faces.rs`, SIL OFL 1.1)
to compact packed u64 tables for `packages/firmware/blood/vana/ui/font_data.blood`.
"""
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[4]
SRC = ROOT / "packages/firmware/shell/src/rendering/font/faces.rs"
OUT = ROOT / "packages/firmware/blood/vana/ui/font_data.blood"

FACES = [
    ("TAG",       " !%+,-./0123456789:?ABCDEFGHIJKLMNOPQRSTUVWXYZ^"),
    ("LABEL",     "".join(map(chr, range(32, 127)))),
    ("HEADING",   " !%'-./0123456789:?ABCDEFGHIJKLMNOPQRSTUVWXYZ^abcdefghijklmnopqrstuvwxyz"),
    ("DIGITS_26", " -./0123456789:%"),
    ("DIGITS_40", " -./0123456789:%"),
    ("HERO",      " -.%0123456789"),
    ("DIGITS_17", " -.0123456789:"),
    ("DIGITS_19", " -.%0123456789km"),
    ("DIGITS_22", " %"),
    ("DIGITS_34", " -.0123456789:"),
    ("NOTE",      " '+,-./0123456789:?ABCDEFGHIJKLMNOPQRSTUVWXYZ^abcdefghiklmnoprstuvwxyz"),
    ("LARGE",     " -%0123456789"),
    ("SIGN_50",   " .0123456789"),
    ("SIGN_32",   " .0123456789"),
    ("SIGN_27",   " ADEINORTUV"),
    ("SIGN_20",   " ADEIKMNORTUV"),
    ("SIGN_18",   " ABCKNRTU"),
    ("SIGN_14",   " ABCKMNRTU"),
    ("CAPTION",   " %0123456789ABCDEFGHIKLMNOPRSTUVWY"),
    ("BODY",      " %+-./0123456789:?ABCDEFGHIKLMNOPRSTUVWXYZ"),
    ("FOOT_20",   " .0123456789"),
    ("TITLE",     " ?ADEFINORSTUV"),
    ("CLOCK",     " -0123456789:"),
]

text = SRC.read_text()

def parse_face(name: str):
    m = re.search(
        rf"pub static {name}: Face = Face \{{\s*"
        rf"height: (\d+),\s*cap: (\d+),\s*top: (\d+),\s*"
        rf"glyphs: &(\w+),\s*bits: &(\w+),",
        text,
    )
    assert m, f"face {name} not found"
    h, cap, top, gname, bname = (
        int(m.group(1)), int(m.group(2)), int(m.group(3)), m.group(4), m.group(5)
    )
    gm = re.search(rf"static {gname}: \[Glyph; (\d+)\] = \[(.*?)\];", text, re.S)
    assert gm, f"glyphs {gname} not found"
    entries = re.findall(r"Glyph::NONE|Glyph \{[^}]+\}", gm.group(2))
    glyphs = []
    for e in entries:
        if e == "Glyph::NONE":
            glyphs.append((0, 0, 0, 0, 0, 0))
        else:
            g = re.search(
                r"offset: (\d+),\s*x: (-?\d+),\s*y: (\d+),\s*w: (\d+),\s*h: (\d+),\s*advance: (\d+)",
                e,
            )
            assert g
            glyphs.append(tuple(int(x) for x in g.groups()))
    bm = re.search(rf"static {bname}: \[u8; (\d+)\] = \[(.*?)\];", text, re.S)
    assert bm, f"bits {bname} not found"
    bits = [int(x, 0) for x in re.findall(r"0x[0-9a-fA-F]+|\d+", bm.group(2))]
    return h, cap, top, glyphs, bits

all_bits = bytearray()
all_glyphs = []
face_meta = []

for name, charset in FACES:
    h, cap, top, glyphs, bits = parse_face(name)
    start_glyph = len(all_glyphs)
    for ch in sorted(charset):
        code = ord(ch)
        idx = code - 0x20
        off, gx, gy, gw, gh, adv = glyphs[idx]
        assert gx + gw <= adv + 1, f"{name} {ch} spills more than one column"
        stride = (gw + 1) // 2
        if gw > 0 and gh > 0:
            if len(all_bits) % 2:
                all_bits.append(0)
            new_off = len(all_bits) // 2
            all_bits.extend(bits[off : off + gh * stride])
        else:
            new_off = 0
        assert new_off < 65536, f"bitmap offset overflow: {new_off}"
        packed = (
            (new_off & 0xFFFF)
            | ((gx & 0xFF) << 16)
            | ((gy & 0xFF) << 24)
            | ((gw & 0xFF) << 32)
            | ((gh & 0xFF) << 40)
            | ((adv & 0xFF) << 48)
            | ((code & 0xFF) << 56)
        )
        all_glyphs.append(packed)
    face_meta.append((name, h, cap, top, start_glyph, len(charset)))

art = (ROOT / "packages/firmware/vana-draw/src/icons/art.rs").read_text()
symbols = art.split("pub static SYMBOLS:", 1)[1]
def add_icon(code, icon, x=0, y=0):
    width, height = map(int, re.findall(r"(?:width|height): (\d+)", icon))
    data = bytes(int(x, 16) for x in re.findall(r"0x[0-9a-f]+", icon))
    assert len(data) == ((width + 1) // 2) * height
    if len(all_bits) % 2:
        all_bits.append(0)
    assert len(all_bits) // 2 < 65536
    all_glyphs.append(len(all_bits) // 2 | x << 16 | y << 24 | width << 32 | height << 40 | width << 48 | ord(code) << 56)
    all_bits.extend(data)


start = len(all_glyphs)
marks = {
    "1": "bars-1", "2": "bars-2", "3": "bars-3", "4": "bars",
    "A": "check-disc", "E": "stop", "G": "target", "I": "play", "J": "check", "K": "pause",
    "B": "chevron", "C": "chevron-right", "D": "span", "F": "flag",
    "H": "phone", "L": "sun-large", "M": "peak", "N": "moon", "P": "power",
    "R": "ramp", "S": "satellite", "T": "tick", "U": "up", "W": "satellite-wide", "X": "trash",
    "Y": "sun", "Z": "sun-small",
}
sensors = art.split("pub static SENSORS_22:", 1)[1].split("pub static SENSORS_26:", 1)[0]
small = {
    "c": "cadence", "g": "generic", "h": "heart", "p": "power",
    "r": "radar", "s": "speed", "t": "speed-cadence",
}
large_sensors = art.split("pub static SENSORS_34:", 1)[1].split("pub static PLUS:", 1)[0]
large = dict(zip("abdefij", small.values(), strict=True))
add_icon("+", art.split("pub static PLUS: Icon = Icon {", 1)[1].split("}", 1)[0])
for source, codes in [(symbols, marks), (sensors, small), (large_sensors, large)]:
    for code, name in sorted(codes.items()):
        icon = re.search(rf"// {name}\n\s*Icon \{{(.*?)\}}", source, re.S)
        assert icon, name
        add_icon(code, icon[1])
puck = art.split("pub static PUCK: Icon = Icon {", 1)[1].split("}", 1)[0]
left, top = map(int, re.findall(r"(?:left|top): (\d+)", puck))
add_icon("v", puck, left, top)
all_glyphs[start:] = sorted(all_glyphs[start:])
assert len({word >> 56 for word in all_glyphs[start:]}) == len(all_glyphs) - start
face_meta.append(("SYMBOL", 34, 34, 0, start, len(all_glyphs) - start))

# SignArt lists banner, badge and chip in SignGlyph enum order. Each icon
# is cropped within its square, itself offset from the sign's origin.
names = re.search(r"pub enum SignGlyph \{(.*?)\}", art, re.S)[1]
signs = art.split("static SIGN_GLYPHS:", 1)[1].split("SignArt {")[1:25]
codes = {"Right": "R", "Left": "L", "SharpRight": "r", "SharpLeft": "l",
         "UTurnLeft": "U", "Back": "B", "Flag": "F"}
for form, (name, height) in enumerate([("BANNER", 82), ("BADGE", 60)]):
    start = len(all_glyphs)
    for glyph, code in sorted(codes.items(), key=lambda item: item[1]):
        index = re.findall(r"(\w+),", names).index(glyph)
        icon = signs[index * 3 + form].split("}", 1)[0]
        x, y, left, top = map(int, re.findall(r"(?:left|top): (\d+)", icon))
        add_icon(code, icon, x + left, y + top)
    face_meta.append((name, height, height, 0, start, len(all_glyphs) - start))

while len(all_bits) % 8 != 0:
    all_bits.append(0)
bit_words = [
    int.from_bytes(all_bits[i : i + 8], "little")
    for i in range(0, len(all_bits), 8)
]

def fmt_u64_table(name: str, vals: list[int], per_line: int = 8) -> str:
    lines = [f"priv const {name}: [u64; {len(vals)}] = ["]
    for i in range(0, len(vals), per_line):
        chunk = ", ".join(f"0x{v:016x}" for v in vals[i : i + per_line])
        lines.append(f"    {chunk},")
    lines.append("]")
    return "\n".join(lines)

face_words = []
for name, h, cap, top, start, count in face_meta:
    fw = h | (cap << 8) | (top << 16) | (start << 24) | (count << 40)
    face_words.append(fw)

out_lines = [
    "// Generated deterministically from `packages/firmware/shell/src/rendering/font/faces.rs`",
    "// and the symbols in packages/firmware/vana-draw/src/icons/art.rs.",
    "// (Nunito, SIL Open Font License 1.1, `packages/firmware/shell/fonts/OFL.txt`).",
    "namespace vana.ui",
    "",
    fmt_u64_table("FONT_FACES", face_words, per_line=6),
    "",
    fmt_u64_table("FONT_GLYPHS", all_glyphs, per_line=8),
    "",
    fmt_u64_table("FONT_BITS", bit_words, per_line=8),
    "",
]
OUT.write_text("\n".join(out_lines))
print(f"Wrote {OUT} ({OUT.stat().st_size} bytes, {len(all_bits)} raw bitmap bytes, {len(all_glyphs)} glyphs)")
