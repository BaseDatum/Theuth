"""Convert python-can test logs to ASAM MDF4 bus-logging files with python-can's MF4Writer (asammdf).

Run: `uv run --with python-can==4.5.0 --with asammdf==8.8.35 --with numpy python gen_bus.py`.
Timestamps are rebased so the recording starts at the writer's start time (t = 0 s in the file)."""
from datetime import datetime, timezone

import can

for src, dst in [("../../../formats-can/tests/fixtures/body_a.log", "can_body_bus.mf4"),
                 ("../../../formats-can/tests/fixtures/test_CanFdMessage.asc", "canfd_bus.mf4")]:
    msgs = list(can.LogReader(src))
    t0 = msgs[0].timestamp
    with can.MF4Writer(dst) as w:
        w._mdf.header.start_time = datetime(2026, 12, 1, 9, 30, tzinfo=timezone.utc)
        w._start_time = 0.0
        for m in msgs:
            m.timestamp = m.timestamp - t0
            w.on_message_received(m)
    print(dst, len(msgs))

# A TDMS file with complex channels (FFT bins), written by npTDMS: `--with nptdms==1.10.0`.
import numpy as np
from nptdms import ChannelObject, GroupObject, RootObject, TdmsWriter

k = np.arange(64)
spec = (np.exp(-k / 20.0) * np.exp(1j * k * np.pi / 16)).astype(np.complex128)
with TdmsWriter("complex_fft.tdms") as w:
    w.write_segment([
        RootObject(properties={"title": "FFT of a decaying chirp"}),
        GroupObject("FFT", properties={"window": "Hann"}),
        ChannelObject("FFT", "bins128", spec, properties={"unit_string": "V", "wf_increment": 10.0, "wf_start_offset": 0.0}),
        ChannelObject("FFT", "bins64", spec.astype(np.complex64), properties={"unit_string": "V"}),
    ])
print("complex_fft.tdms", len(spec))
