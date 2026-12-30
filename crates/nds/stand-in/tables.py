#!/usr/bin/env python3
"""Writes the ARM7 BIOS's three sound tables as C, from formulas.

The sine and pitch tables end where GBATEK says theirs do (0x7FF5, 0xFF8A). For the volume
table GBATEK only gives the length and the range. The formula here is what sound drivers use it
for: 0.1 dB a step up to 0 dB, made 2, 4 and 16 times louder below -6, -12 and -24 dB, where
they set the channel's own divider to the same. It has not been compared with a console.
"""
import math

sines = [round(math.sin(math.pi / 128 * n) * 0x7FFF) for n in range(0x40)]
pitches = [round((2 ** (n / 768) - 1) * 0x10000) for n in range(0x300)]


def volume(n):
    level = n - 723
    louder = 16 if level < -240 else 4 if level < -120 else 2 if level < -60 else 1
    return min(127, round(127 * 10 ** (level / 200) * louder))


volumes = [volume(n) for n in range(0x2D4)]
assert sines[-1] == 0x7FF5 and pitches[-1] == 0xFF8A and volumes[-1] == 0x7F


def table(kind, name, values):
    print(f"const {kind} {name}[{len(values)}] = {{")
    for at in range(0, len(values), 12):
        print("\t" + ", ".join(str(v) for v in values[at : at + 12]) + ",")
    print("};")


table("unsigned short", "sines", sines)
table("unsigned short", "pitches", pitches)
table("unsigned char", "volumes", volumes)
