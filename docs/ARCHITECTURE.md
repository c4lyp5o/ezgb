# ezgb architecture

## The module contract

Each hardware block owns its state and exposes explicit operations. The machine
is the only place that connects the blocks:

- `romzip`: reads a ROM file that is a `.zip` (stored or deflated, CRC-32
  checked) and returns the first `.gb`/`.gbc` entry; [`inflate`] is a small
  RFC 1951 decoder so no crate is needed. A plain image passes through.
- `cartridge`: the header parse, the CGB flag, the MBC1/2/3/5 bank
  controllers (MBC3 with its RTC), battery SRAM, and an explicit error naming
  any unsupported mapper.
- `cpu`: the Sharp SM83 through a `Bus` trait (`read`, `write`, `idle`, one
  call per machine cycle), with the full opcode table, the CB page, the EI
  delay, HALT and the HALT bug.
- `ppu`: the registers, VRAM (two banks on CGB), OAM, the DMG and CGB
  palettes, and a scanline renderer — mode 2/3/0/1 by `ppu_dot`, 456 dots a
  line, 154 lines a frame.
- `apu`: the two pulse channels (one with sweep), the wave channel, the noise
  channel, the 512 Hz frame sequencer, and 44.1 kHz output through a Q16
  sample accumulator.
- `machine`: the CPU's address bus (ROM, VRAM, WRAM with CGB banking, OAM,
  I/O, HRAM, IE), the timer (DIV/TIMA/TMA/TAC), the serial port, OAM and CGB
  HDMA, the joypad, and interrupt dispatch.
- `state`, `rewind`: the versioned save-state encode/decode and the snapshots
  rewind steps back through.
- `frame`, `present`, `fb`, `video`: the finished picture, the plain window,
  the `0x00RRGGBB` surface the menus draw on, and the picture filters.
- `pace`: holding the game to the frame rate and the fast-forward speeds.
- `ui`: the launcher, browser, pause menu and settings (`font`, `draw`,
  `widgets`, `config`, `audio`, `pad`, `gamepad`, `app`).

## The clock

Everything is counted in T-cycles. One CPU machine cycle is 4 T-cycles, or 2
in CGB double speed (the CPU clock is doubled, while the PPU and APU stay on
the base 4.194304 MHz clock). The PPU advances 456 dots a line and 154 lines a
frame; VBlank is line 144. The timer's DIV counter is 16 bits, clocked at the
CPU clock (so it advances 4 per machine cycle in double speed), and TIMA
ticks when the TAC-selected bit falls. The APU counts the same T-cycles and
emits a sample every `4194304 / 44100` T-cycles in Q16.

## The PPU

A scanline renderer: at dot 0 of a visible line the whole line is drawn from
VRAM, OAM, SCX/SCY and the palette into the `0x00RRGGBB` frame. Mode 2 (OAM)
and mode 3 (transfer) cover the line's budget; the machine derives STAT mode
and the LYC/STAT interrupt from `ppu_dot` and `ly`. Sprites are ranked by X,
then OAM index, 10 per line on DMG and 10 on CGB, with the DMG 8×16 and CGB
VRAM-bank attribute rules. The window is drawn when WX ≤ the dot and LY ≥ WY.

Not modelled: dot-exact mode 3 length, the OAM-corruption bug, and the DMG's
STAT interrupt blocking quirk.

## The APU

The four channels are plain structs (pulse, wave, noise) reset and triggered
by the register writes in `Apu::write`. The frame sequencer steps every 8,192
T-cycles (512 Hz): length at steps 0, 2, 4, 6, sweep at 2 and 6, envelope at
7. Length loads, the trigger rules, the power-off clearing and the read masks
follow the DMG/CGB documentation. The output mixes the four channels through
NR50/NR51 into stereo, with a DC-avoiding high-pass.

## Save states

`Machine::save` writes a versioned blob (`EZGBST001` magic, the ROM's 64-bit
id, then CPU, PPU, APU, WRAM, HRAM, timer, serial, cartridge bank state and
SRAM, then the frame). `Machine::load` checks the magic, the ROM id, every
length, and rejects trailing bytes, so a state from another ROM or a truncated
file fails with a message instead of corrupting the run.

## The Game Boy Advance core

A second machine lives beside the Game Boy one:

- `arm7`: the ARM7TDMI in ARM and Thumb state against a small `ArmBus` trait
  (`read8/16/32`, `write8/16/32`, `fetch16/32`, `swi`). Banked registers per
  mode, SWP, multiply/long multiply, block transfers with the ARMv4
  base-in-rlist and empty-rlist rules, the PC+12 store quirk, misaligned
  rotate loads.
- `gba`: `GbaCart` (header title, ROM, save chip), `GbaBus` (BIOS
  16 KiB, EWRAM 256 KiB mirrored twice, IWRAM 32 KiB, IO, palette 1 KiB, VRAM
  96 KiB, OAM 1 KiB, ROM modulo its size), the IO registers the tests touch,
  four timers, VBlank/HBlank/VCount interrupts, DMA 0-3, a scanline PPU for
  modes 0-5 (layered compositor: WIN0/WIN1/OBJWIN+WINOUT, BLDCNT blend,
  brighten and darken, mosaic, OBJ sprites), the legacy sound channels and
  FIFO Direct Sound, cartridge saves (SRAM, Flash 64K/128K with chip-ID
  mode, EEPROM 512 B/8 K over the DMA3 bit-serial protocol), and HLE for the
  BIOS SWIs the test ROMs use (VBlankIntrWait, Div, Sqrt, CpuSet, CpuFastSet,
  LZ77/RL/Diff decompressors). `Gba::new(cart)` starts after the BIOS
  hand-off; `Gba::with_bios(cart, image)` uses a real BIOS image if you
  supply one.
- `Gba::step` runs one CPU instruction and advances the frame/line counters;
  `run_frame` runs to the next VBlank. `save`/`load` serialize the CPU, bus
  memories, IO, timers, PPU, sound and frame with magic `EZGBAST02`.

## Scope

Game Boy and Game Boy Color: MBC1, MBC2, MBC3 (with RTC) and MBC5, DMG and
CGB palettes, CGB double speed, WRAM banking, OAM DMA and HDMA, the serial
port, the joypad. Game Boy Advance: the ARM7TDMI (ARM + Thumb), the memory
map, the timers, modes 0-5 with windows/blending/mosaic and OBJ, DMA, sound,
saves and the BIOS SWIs above. Not modelled: the Super Game Boy, the OAM
bug's exact timing, and dot-exact PPU timing. Unsupported mappers fail at
load.
