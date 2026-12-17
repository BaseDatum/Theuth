#!/usr/bin/env python3
"""Generate small CAN logs whose frames match opendbc's comma_body.dbc (MIT).

Writes body_a.log (candump -l), body_a.asc (Vector ASC) with the same frames, and body_b.log: a variant with a
changed MOTORS_DATA rate, BODY_DATA battery voltage drifting lower, TORQUE_CMD removed and an extra 0x7DF id.
Deterministic: no randomness.
"""
import math, os

HERE = os.path.dirname(os.path.abspath(__file__))
T0 = 1700000000.0

def put_be(data, start, size, raw):
    """Motorola (@0): start = MSB bit in sawtooth numbering."""
    pos = start
    for i in range(size):
        bit = (raw >> (size - 1 - i)) & 1
        b, k = divmod(pos, 8)
        if bit:
            data[b] |= 1 << k
        else:
            data[b] &= ~(1 << k) & 0xFF
        pos = pos + 15 if pos % 8 == 0 else pos - 1

def to_raw(v, size, signed, factor=1.0, offset=0.0):
    r = int(round((v - offset) / factor))
    if signed and r < 0:
        r += 1 << size
    return r & ((1 << size) - 1)

def frames(variant):
    out = []
    dur = 5.0
    # MOTORS_DATA 513 @ 100 Hz (variant b: 50 Hz)
    period = 0.01 if variant == "a" else 0.02
    n = int(dur / period)
    for i in range(n):
        t = i * period
        d = bytearray(8)
        put_be(d, 7, 16, to_raw(400 * math.sin(2 * math.pi * 0.4 * t), 16, True))
        put_be(d, 23, 16, to_raw(380 * math.sin(2 * math.pi * 0.4 * t + 0.3), 16, True))
        put_be(d, 51, 4, i % 16)
        put_be(d, 63, 8, (sum(d[:7]) + 0x42) & 0xFF)
        out.append((t + 0.0003, "can0", 513, False, bytes(d)))
    # BODY_DATA 515 @ 10 Hz, 4 bytes
    for i in range(int(dur * 10)):
        t = i * 0.1
        d = bytearray(4)
        put_be(d, 7, 8, to_raw(20 + 4 * t / dur, 8, False, 0.1))  # MCU_TEMP 20 → 24 °C
        volt = 41.5 - (0.4 if variant == "a" else 1.6) * t / dur
        put_be(d, 15, 16, to_raw(volt, 16, False, 0.01))
        put_be(d, 31, 7, to_raw(90 - 2 * t, 7, False))
        put_be(d, 24, 1, 1 if t > 2.5 else 0)
        out.append((t + 0.0051, "can0", 515, False, bytes(d)))
    # TORQUE_CMD 592 @ 50 Hz, 6 bytes (only in a)
    if variant == "a":
        for i in range(int(dur * 50)):
            t = i * 0.02
            d = bytearray(6)
            put_be(d, 7, 16, to_raw(120 * math.sin(2 * math.pi * 0.4 * t), 16, True))
            put_be(d, 23, 16, to_raw(-120 * math.sin(2 * math.pi * 0.4 * t), 16, True))
            put_be(d, 35, 4, i % 16)
            out.append((t + 0.0077, "can1", 592, False, bytes(d)))
    else:
        for i in range(int(dur * 2)):
            t = i * 0.5
            out.append((t + 0.0101, "can1", 0x7DF, False, bytes([0x02, 0x01, 0x0D, 0x55, 0x55, 0x55, 0x55, 0x55])))
    # An extended-id frame, a CAN FD frame and an error frame
    out.append((1.25, "can1", 0x18FEF100, True, bytes([0xFF, 0xFF, 0x00, 0x34, 0x12, 0xFF, 0xFF, 0xFF])))
    out.append((2.5, "can1", 0x123, "fd", bytes(range(16))))
    out.append((3.75, "can0", None, "err", bytes(8)))
    out.sort(key=lambda f: f[0])
    return out

def write_candump(path, fr):
    with open(path, "w") as f:
        for t, ch, cid, kind, data in fr:
            ts = f"({T0 + t:.6f})"
            if kind == "err":
                f.write(f"{ts} {ch} 20000004#{data.hex().upper()}\n")
            elif kind == "fd":
                f.write(f"{ts} {ch} {cid:03X}##1{data.hex().upper()}\n")
            elif kind is True:
                f.write(f"{ts} {ch} {cid:08X}#{data.hex().upper()}\n")
            else:
                f.write(f"{ts} {ch} {cid:03X}#{data.hex().upper()}\n")

def write_asc(path, fr):
    with open(path, "w") as f:
        f.write("date Tue Nov 14 10:13:20.000 pm 2023\nbase hex  timestamps absolute\ninternal events logged\n// version 13.0.0\n")
        f.write("Begin Triggerblock Tue Nov 14 10:13:20.000 pm 2023\n   0.000000 Start of measurement\n")
        for t, ch, cid, kind, data in fr:
            n = 1 if ch == "can0" else 2
            hx = " ".join(f"{b:02X}" for b in data)
            if kind == "err":
                f.write(f"{t:11.6f} {n}  ErrorFrame\n")
            elif kind == "fd":
                f.write(f"{t:11.6f} CANFD {n:3d} Rx {cid:8X}                                   1 0 a 16 {hx}        0    0     3000        0        0        0        0        0\n")
            else:
                idt = f"{cid:X}x" if kind is True else f"{cid:X}"
                f.write(f"{t:11.6f} {n}  {idt:<15} Rx   d {len(data):x} {hx}  Length = 0 BitCount = 0 ID = {cid}{'x' if kind is True else ''}\n")
            if abs(t - 1.0003) < 1e-9:
                f.write(f"{t:11.6f} 1  Statistic: D 100 R 0 XD 0 XR 0 E 0 O 0 B 12.00%\n")
        f.write("End TriggerBlock\n")

if __name__ == "__main__":
    a = frames("a")
    write_candump(os.path.join(HERE, "body_a.log"), a)
    write_asc(os.path.join(HERE, "body_a.asc"), a)
    write_candump(os.path.join(HERE, "body_b.log"), frames("b"))
