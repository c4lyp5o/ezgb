#!/usr/bin/env python3
"""Convert SingleStepTests ARM7TDMI binary tests into a compact fixture.

usage: arm7_to_bin.py V1_DIR OUT_BIN [CASES_PER_FILE]

Reads <dir>/*.json.bin (the transcode_json.py format: magic 0xD33DBAE0, u32
count, then per test a length-prefixed state, state, transactions, opcodes
record) and takes the first N cases of each file.

Output (little-endian):
  magic "EZGARM01", tests u32
  per test:
    init:  cpsr u32, r[16] u32, fiq[7] u32, svc[2] u32, abt[2] u32,
           irq[2] u32, und[2] u32, spsr[5] u32, pipeline[2] u32,
           access u8
    final: same, without pipeline/access (cpu state only)
    ntx u16, then per tx: kind u8, size u8, addr u32, data u32
    opcode u32, base_addr u32
"""
import os
import struct
import sys

src, out_path = sys.argv[1], sys.argv[2]
per_file = int(sys.argv[3]) if len(sys.argv) > 3 else 200


def load_state(b, p):
    """State block: i32 size (168), i32 pad, then 40 u32:
    r[16], fiq[7], svc[2], abt[2], irq[2], und[2], cpsr, spsr[5], pipeline[2], access."""
    v = struct.unpack_from("<40I", b, p + 8)
    return list(v[0:16]) + list(v[16:23]) + list(v[23:25]) + list(v[25:27]) + \
        list(v[27:29]) + list(v[29:31]) + [v[31]] + list(v[32:37]) + \
        [v[37], v[38], v[39]]


def load_tx(b, p):
    n = struct.unpack_from("<i", b, p + 8)[0]
    out = []
    q = p + 12
    for _ in range(n):
        out.append(struct.unpack_from("<6I", b, q))
        q += 24
    return out


def decode(b, p):
    overall = struct.unpack_from("<i", b, p)[0]
    q = p + 4
    ssz = struct.unpack_from("<i", b, q)[0]
    ini = load_state(b, q)
    q += ssz
    ssz = struct.unpack_from("<i", b, q)[0]
    fin = load_state(b, q)
    q += ssz
    txs = load_tx(b, q)
    q += struct.unpack_from("<i", b, q)[0]
    op, base = struct.unpack_from("<II", b, q + 8)
    return p + overall, ini, fin, txs, op, base


def pack_state(s, with_pipe):
    out = struct.pack("<I", s[31])            # cpsr
    out += struct.pack("<16I", *s[0:16])      # r
    out += struct.pack("<15I", *s[16:31])     # banked fiq/svc/abt/irq/und
    out += struct.pack("<5I", *s[32:37])      # spsr
    if with_pipe:
        out += struct.pack("<3I", s[37], s[38], s[39])   # pipeline + access
    return out


names = sorted(f for f in os.listdir(src) if f.endswith(".json.bin"))
blob = bytearray()
count = 0
for name in names:
    b = open(os.path.join(src, name), "rb").read()
    magic, n = struct.unpack_from("<II", b, 0)
    if magic != 0xD33DBAE0:
        print("skip (bad magic):", name)
        continue
    p = 8
    cases = 0
    while cases < min(per_file, n):
        p, ini, fin, txs, op, base = decode(b, p)
        blob += struct.pack("<I", op) + struct.pack("<I", base)
        blob += pack_state(ini, True)
        blob += pack_state(fin, False)
        blob += struct.pack("<H", len(txs))
        for t in txs:
            blob += struct.pack("<BBI I", t[0] & 0xFF, t[1] & 0xFF, t[2], t[3])
        cases += 1
        count += 1

with open(out_path, "wb") as f:
    f.write(b"EZGARM01")
    f.write(struct.pack("<I", count))
    f.write(blob)
print(f"wrote {count} cases from {len(names)} files to {out_path}")
