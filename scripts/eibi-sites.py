#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""The transmitter sites of EiBi's README.TXT (section D IV) as CSV:
country;code;lat;lon (degrees), no code: the country's usual site.

  scripts/eibi-sites.py README.TXT > crates/markers/data/eibi-sites.csv
"""
import re
import sys

AT = re.compile(r"(\d{1,2})([NS])(\d\d)(?:'(\d\d)\"?)?'?-(\d{1,3})([EW])(\d\d)(?:'(\d\d)\"?)?")


def main():
    text = open(sys.argv[1], encoding="latin-1").read().replace("\r", "")
    text = text[text.index("IV) Transmitter site codes."):]
    country, seen = None, set()
    for line in text.split("\n"):
        m = re.match(r"   ([A-Z]{1,3}): +(.*)", line)
        if m:
            country, rest = m.groups()
        elif country and re.match(r"        \S", line):
            rest = line.strip()
        else:
            continue
        at = AT.search(rest)
        if not at:
            continue
        code = re.match(r"([A-Za-z0-9]{1,3})-", rest[: at.start()])
        # "Meyerton 26S35-28E08 except:": the country's own
        code = code.group(1) if code else ""
        if (country, code) in seen:
            continue
        seen.add((country, code))
        g = at.groups()
        lat = int(g[0]) + int(g[2]) / 60 + int(g[3] or 0) / 3600
        lon = int(g[4]) + int(g[6]) / 60 + int(g[7] or 0) / 3600
        print(f"{country};{code};{lat if g[1] == 'N' else -lat:.2f};{lon if g[5] == 'E' else -lon:.2f}")


main()
