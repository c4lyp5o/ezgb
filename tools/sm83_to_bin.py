#!/usr/bin/env python3
"""Convert SingleStepTests SM83 JSON files into a compact binary fixture.

usage: sm83_to_bin.py JSON_DIR OUT_BIN [CASES_PER_FILE] [SAMPLE_FILES]

Reads <dir>/*.json (00.json ... ff.json, cb 00.json ... cb ff.json), takes the
first N cases of each, and writes a little-endian blob:

  magic "EZGBST1\\0"   tests u32
  per test:
    is_cb u8, op u8
    init:  pc u16, sp u16, a b c d e f h l u8, ime u8, ei u8
           ram: count u16, then (addr u16, val u8)
    final: same fields, same ram encoding (only the entries listed)
    cycles: count u16, then per cycle: addr u16, kind u8 (0=read,1=write,
            2=idle "---"), val u8
"""
import json, os, struct, sys

src, out_path = sys.argv[1], sys.argv[2]
per_file = int(sys.argv[3]) if len(sys.argv) > 3 else 1000
sample_files = int(sys.argv[4]) if len(sys.argv) > 4 else 0  # 0 = all

def pack_state(st):
    return struct.pack("<HH10B", st["pc"], st["sp"], st["a"], st["b"], st["c"], st["d"],
                       st["e"], st["f"], st["h"], st["l"], st.get("ime", 0) & 1,
                       st.get("ei", 0) & 1)

def pack_ram(ram):
    b = struct.pack("<H", len(ram))
    for addr, val in ram:
        b += struct.pack("<HB", addr, val)
    return b

def pack_cycles(cycles):
    b = struct.pack("<H", len(cycles))
    for addr, val, flags in cycles:
        kind = 1 if "w" in flags else (0 if "r" in flags else 2)
        b += struct.pack("<HBB", addr & 0xFFFF, kind, val & 0xFF)
    return b

names = sorted(f for f in os.listdir(src) if f.endswith(".json"))
if sample_files:
    # Even spread over the whole suite, always including the CB page.
    step = max(1, len(names) // (sample_files - 20))
    picked = names[::step][: sample_files - 40]
    picked += [f"cb {i:02x}.json" for i in range(0, 0x100, 8)]
    picked = sorted(set(picked) & set(names))
else:
    picked = names

chunks, count = [], 0
for name in picked:
    text = name[:-5]
    if text.startswith("cb "):
        is_cb, op = 1, int(text[3:], 16)
    else:
        is_cb, op = 0, int(text, 16)
    for t in json.load(open(os.path.join(src, name)))[:per_file]:
        i, f = t["initial"], t["final"]
        chunks.append(struct.pack("<BB", is_cb, op))
        chunks.append(pack_state(i) + pack_ram(i["ram"]))
        chunks.append(pack_state(f) + pack_ram(f["ram"]))
        chunks.append(pack_cycles(t["cycles"]))
        count += 1

blob = b"EZGBST1\0" + struct.pack("<I", count) + b"".join(chunks)
with open(out_path, "wb") as fh:
    fh.write(blob)
print(f"{out_path}: {count} cases from {len(picked)} opcodes, {len(blob)} bytes")
