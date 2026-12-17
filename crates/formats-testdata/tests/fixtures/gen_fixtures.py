"""Regenerate the synthetic MDF/TDMS fixtures: `uv pip install asammdf==8.8.35 nptdms==1.14.0 numpy`, then run here."""
from datetime import datetime, timezone

import numpy as np
from asammdf import MDF, Signal
from nptdms import ChannelObject, GroupObject, RootObject, TdmsWriter

GEAR = {f"val_{i}": i for i in range(6)} | {f"text_{i}": t for i, t in enumerate(["N", "1st", "2nd", "3rd", "4th", "5th"])}


def mdf(version, variant, path):
    m = MDF(version=version)
    m.header.comment = f"Test-bench run {variant}: synthetic engine warm-up and drive cycle"
    m.header.author = "theuth fixtures"
    m.header.start_time = datetime(2026, 12, 1, 9, 30, 0, tzinfo=timezone.utc)
    t = np.arange(0, 10, 0.01)
    rpm = 900 + 2500 * np.clip(np.sin(t / 3.2), 0, None) + (300 if variant == "b" else 0) * (t > 5)
    raw = np.round(rpm / 0.25).astype(np.uint16)
    eng = [
        Signal(raw, t, name="EngineSpeed", unit="rpm", conversion={"a": 0.25, "b": 0.0}, comment="crank speed"),
        Signal((20 + 7 * t).astype(np.float32), t, name="CoolantTemp", unit="degC"),
        Signal(np.minimum((t // 2).astype(np.uint8), 5), t, name="Gear", conversion=dict(GEAR)),
    ]
    if variant == "a":
        eng.append(Signal((50 + 40 * np.sin(t)).astype(np.float32), t, name="ThrottlePos", unit="%"))
    else:
        eng.append(Signal((2.0 + 0.3 * t).astype(np.float32), t, name="OilPressure", unit="bar"))
    m.append(eng, acq_name="Engine", comment="ECU 100 Hz")
    tv = np.arange(0, 10, 0.1)
    veh = [
        Signal(12 * tv + 3 * np.sin(tv), tv, name="VehicleSpeed", unit="km/h"),
        Signal(np.where((tv > 6) & (tv < 7.5), 35.0, 0.0), tv, name="BrakePressure", unit="bar"),
    ]
    m.append(veh, acq_name="Vehicle", comment="chassis 10 Hz")
    if version >= "4.00":
        m.attach(b"idle_rpm=900\nmax_rpm=6500\n", file_name="calibration.txt", comment="ECU calibration", embedded=True, compression=False)
    m.save(path, overwrite=True)


def tdms(variant, path):
    start = np.datetime64("2026-12-01T09:30:00")
    root = RootObject(properties={"name": f"bench run {variant}", "author": "theuth fixtures", "description": "synthetic DAQ capture"})
    thermal = GroupObject("Thermal", properties={"location": "cell 3"})
    vib = GroupObject("Vibration", properties={"sensor": "PCB 352C33"})
    log = GroupObject("Log")
    t = np.arange(0, 60, 0.5)
    i = np.arange(2000) / 1000.0
    off = 1.5 if variant == "b" else 0.0
    wf = lambda inc: {"wf_start_time": start, "wf_increment": inc, "wf_start_offset": 0.0, "wf_xname": "Time", "wf_xunit_string": "s"}
    chans = [
        ChannelObject("Thermal", "inlet", 20 + 0.2 * t + off, properties=wf(0.5) | {"unit_string": "degC"}),
        ChannelObject("Thermal", "outlet", 22 + 0.25 * t, properties=wf(0.5) | {"unit_string": "degC"}),
        ChannelObject("Vibration", "accel_x", (np.sin(2 * np.pi * 50 * i) * (1.4 if variant == "b" else 1.0)).astype(np.float32), properties=wf(0.001) | {"unit_string": "m/s^2"}),
    ]
    if variant == "a":
        chans.append(ChannelObject("Vibration", "accel_y", (0.5 * np.cos(2 * np.pi * 20 * i)).astype(np.float32), properties=wf(0.001) | {"unit_string": "m/s^2"}))
    else:
        chans.append(ChannelObject("Vibration", "accel_z", (0.2 * np.sin(2 * np.pi * 5 * i)).astype(np.float32), properties=wf(0.001) | {"unit_string": "m/s^2"}))
    ts = start + (np.arange(40) * 250).astype("timedelta64[ms]")
    chans += [
        ChannelObject("Log", "Time", ts),
        ChannelObject("Log", "Pressure", (1.0 + 0.05 * np.arange(40)).astype(np.float64), properties={"unit_string": "bar"}),
        ChannelObject("Log", "Status", np.array(["idle" if k < 10 else "run" for k in range(40)])),
        ChannelObject("Log", "Count", np.arange(40, dtype=np.int32)),
    ]
    with TdmsWriter(path) as w:
        w.write_segment([root, thermal, vib, log] + chans[:2])
        w.write_segment(chans[2:])
        # A second segment for Thermal exercises multi-segment append and metadata reuse.
        w.write_segment([ChannelObject("Thermal", "inlet", 20 + 0.2 * (t + 60) + off), ChannelObject("Thermal", "outlet", 22 + 0.25 * (t + 60))])


mdf("4.10", "a", "engine_a.mf4")
mdf("4.10", "b", "engine_b.mf4")
mdf("3.30", "a", "engine_a.mdf")
tdms("a", "bench_a.tdms")
tdms("b", "bench_b.tdms")
