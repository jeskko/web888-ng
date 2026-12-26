#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""The weights of the RADE V2 receiver, from freedv/rade_c's C sources to a
binary file in libopus's blob format (crates/rade/src/nn.rs reads it):

    weights.py RADE_C/src crates/rade/model/rade-v2.bin [--float]

The decoder's large layers are in the sources twice, as float and as int8.
The int8 ones are written; with --float the float ones instead (to compare
the two)."""

import re
import struct
import sys

TYPES = {"float": (0, "f"), "int": (1, "i"), "opus_int8": (3, "b")}


def arrays(path):
    text = open(path, encoding="latin-1").read()
    for m in re.finditer(r"static const (\w+) (\w+)\[(\d+)\] = \{(.*?)\};", text, re.S):
        if m[1] not in TYPES or m[2].endswith("subias"):
            continue
        kind, code = TYPES[m[1]]
        num = float if code == "f" else int
        v = [num(x.rstrip("f")) for x in m[4].replace("\n", " ").split(",") if x.strip()]
        assert len(v) == int(m[3]), m[2]
        yield m[2], kind, struct.pack(f"<{len(v)}{code}", *v)


def main():
    src, out = sys.argv[1:3]
    keep_float = "--float" in sys.argv
    a = [x for f in ("rade_dec_v2_data.c", "rade_sync_data.c") for x in arrays(f"{src}/{f}")]
    names = {n for n, _, _ in a}
    with open(out, "wb") as f:
        for name, kind, data in a:
            twin = name.endswith("_float") and name[:-5] + "int8" in names
            int8 = name.endswith("_int8")
            if (keep_float and int8) or (twin and not keep_float):
                continue
            if keep_float and name.endswith("_scale"):
                continue
            block = (len(data) + 63) // 64 * 64
            f.write(struct.pack("<4siiii44s", b"DNNw", 0, kind, len(data), block, name.encode()))
            f.write(data.ljust(block, b"\0"))
            print(f"{len(data):9} {name}")


main()
