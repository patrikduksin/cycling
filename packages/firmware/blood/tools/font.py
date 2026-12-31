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
    ("TAG",       " !%-./0123456789:?ABCDEFGHIJKLMNOPQRSTUVWXYZ^"),
    ("LABEL",     " !%-./0123456789:?ABCDEFGHIJKLMNOPQRSTUVWXYZ^abcdefghijklmnopqrstuvwxyz"),
    ("HEADING",   " !%-./0123456789:?ABCDEFGHIJKLMNOPQRSTUVWXYZ^abcdefghijklmnopqrstuvwxyz"),
    ("DIGITS_26", " -./0123456789:%"),
    ("DIGITS_40", " -./0123456789:%"),
    ("HERO",      " -.0123456789"),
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
    for ch in charset:
        code = ord(ch)
        idx = code - 0x20
        off, gx, gy, gw, gh, adv = glyphs[idx]
        stride = (gw + 1) // 2
        if gw > 0 and gh > 0:
            new_off = len(all_bits)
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
print(f"Wrote {OUT} ({len(out_lines)} lines, {len(OUT.read_text())} bytes, {len(all_bits)} raw bitmap bytes, {len(all_glyphs)} glyphs)")
