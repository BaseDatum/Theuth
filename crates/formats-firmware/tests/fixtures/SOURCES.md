# Test fixtures

| File | Origin | Licence |
|---|---|---|
| `blinky.c`, `blinky2.c`, `link.ld` | Written for this crate: a tiny Cortex-M4 program and linker script (`blinky2.c` grows `lookup`, adds `log_event`, lengthens the banner). | AGPL-3.0-or-later (this repository) |
| `blinky.elf`, `blinky2.elf` | Built from the sources above: `clang --target=thumbv7em-none-eabi -mcpu=cortex-m4 -Os -g -ffreestanding -fno-builtin -nostdlib -c`, linked with `rust-lld -flavor gnu -T link.ld --build-id=sha1 -z max-page-size=256`. | AGPL-3.0-or-later (this repository) |
| `blinky.hex`, `blinky2.hex`, `blinky.srec`, `blinky.bin` | `rust-objcopy -O ihex` / `-O srec` / `-O binary` of the ELF files (reference output for the converters). | AGPL-3.0-or-later (this repository) |
| `ARM_Example.svd` | ARM CMSIS_5, `CMSIS/Utilities/ARM_Example.svd`: <https://github.com/ARM-software/CMSIS_5/blob/develop/CMSIS/Utilities/ARM_Example.svd> | BSD-3-Clause (header in the file), © 2012-2014 ARM Limited |
| `ARM_Example_v2.svd` | `ARM_Example.svd` with a `STATUS` register added to TIMER0, `CR` reset value 0→1 and `COUNT` access read-write→read-only, for diff tests. | BSD-3-Clause, derived from the above |
| `board.dts`, `board.dtb` | Written for this crate (modelled on QEMU `virt`); compiled with `dtc 1.8.1 -I dts -O dtb`. | AGPL-3.0-or-later (this repository) |

Optional larger sample (not committed; its test skips when absent): `/tmp/fwfix/STM32F030.svd` from
<https://github.com/cmsis-svd/cmsis-svd-data/blob/main/data/STMicro/STM32F030.svd>.

## Waveforms (VCD / FST)

| File | Origin | Licence |
|---|---|---|
| `uart.vcd`, `uart_v2.vcd` | Written for this crate (clock, reset, an 8-bit `data` bus with `valid` and `tx`; v2 sends 0x44 instead of 0x43 at 120 ns and adds `state[3:0]`). | AGPL-3.0-or-later (this repository) |
| `counter.vcd`, `counter.fst` | wellen test inputs `wellen/inputs/surfer/counter.vcd` and `counter.vcd.fst` (same waveform in both encodings): <https://github.com/ekiwi/wellen/tree/main/wellen/inputs/surfer> | Distributed with wellen (BSD-3-Clause repository) |
| `verilator_basic.fst` | wellen test input `wellen/inputs/verilator/basic_test.fst` (Verilator output) | Distributed with wellen (BSD-3-Clause repository) |
| `adc_capture.vcd` | Written for this crate (1 ps timescale, a 12-bit bus, a real-valued `volts`, an event and an integer counter). | AGPL-3.0-or-later (this repository) |
| `ghdl_record.ghw`, `ghdl_record.vhdl` | wellen test input `wellen/inputs/ghdl/oscar/test.ghw` and its VHDL source (GHDL output; record, enum and 9-value std_logic signals) | Distributed with wellen (BSD-3-Clause repository) |
