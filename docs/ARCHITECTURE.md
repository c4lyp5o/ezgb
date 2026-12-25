# ezgb architecture

## The module contract

Each hardware block owns its state and exposes explicit operations. The machine
is the only place that connects the blocks:

- `romzip`: reads a ROM file that is a `.zip` (stored or deflated, CRC-32
  checked) and returns the first `.gb`/`.gbc`/`.gba` entry; `inflate` is a small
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
  channel and the 512 Hz frame sequencer, for the DMG, the CGB and (with a
  second wave bank) the Game Boy Advance.
- `blip`: turns level changes at exact cycles into 44.1 kHz stereo, with
  band-limited steps.
- `machine`: the CPU's address bus (ROM, VRAM, WRAM with CGB banking, OAM,
  I/O, HRAM, IE), the timer (DIV/TIMA/TMA/TAC), the serial port, OAM and CGB
  HDMA, the joypad, and interrupt dispatch.
- `console`: `Console::Gb` or `Console::Gba`, the one interface the command
  line, the window and the Android app use. Pads are the Game Boy Advance's
  ten key bits; `gb_pad` narrows them.
- `state`, `rewind`: the versioned save-state encode/decode and the snapshots
  rewind steps back through.
- `frame`, `present`, `fb`, `video`: the finished picture, the plain window,
  the `0x00RRGGBB` surface the menus draw on, and the picture filters.
- `pace`: holding the game to the frame rate or the screen's refresh, and the fast-forward speeds.
- `ui`: the launcher, browser, pause menu and settings (`font`, `draw`,
  `widgets`, `config`, `audio`, `pad`, `gamepad`, `app`). `App` has no window
  in it, so tests drive it; `run` gives it one. Only `gamepad` and `app` need
  `--features window`: the Android app uses the rest.

## The clock

Everything is counted in T-cycles. One CPU machine cycle is 4 T-cycles, or 2
in CGB double speed (the CPU clock is doubled, while the PPU and APU stay on
the base 4.194304 MHz clock). The PPU advances 456 dots a line and 154 lines a
frame; VBlank is line 144. The timer's DIV counter is 16 bits, clocked at the
CPU clock (so it advances 4 per machine cycle in double speed), and TIMA
ticks when the TAC-selected bit falls.

`Machine::tick` only adds to `debt`. When it reaches `next`, the earliest
moment the timer, the serial port or the PPU can do something the CPU would
notice, `sync` brings them up to date. HALT jumps from one such moment to the
next. The APU runs when its registers are used and at the end of a frame.

## The PPU

A scanline renderer: at dot 0 of a visible line `Ppu::start_line`
draws all of it, a tile at a time, into the `0x00RRGGBB` frame. The machine
derives the STAT mode and the LYC/STAT interrupt from `ppu_dot` and `ly`.
Ten sprites a line, ranked by X on a DMG and by OAM order on a CGB. The window
counts its own lines.

Not modelled: dot-exact mode 3 length, the OAM-corruption bug, and the DMG's
STAT interrupt blocking quirk.

## The APU

`Apu::run` moves from one channel edge to the next and tells `blip` how far
the output moved, so its cost follows the notes, not the clock. The frame
sequencer steps when DIV's bit falls: length at steps 0, 2, 4 and 6, sweep at 2
and 6, envelope at 7. Length loads, trigger rules, wave RAM while it plays, and
power-off follow the DMG or the CGB. With sound capture off the state still
moves exactly the same.

## Save states

`Machine::save` writes a versioned blob (`EZGBST002` magic, the ROM's 64-bit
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
- `gba`: `GbaBus`, the memory map with its mirrors, open bus and wait states,
  the read-ahead of the cartridge, four timers, DMA 0-3, interrupts, and
  `Gba`, the frame loop. `now` counts cycles; the bus looks up from the CPU
  only when `now` passes `until`, the next event.
- `gba_ppu`: modes 0-5, a line at a time when its HBlank starts. Each layer
  makes a row of 15-bit colours, and the rows are laid over each other by
  priority. Lines without colour effects take a shorter path.
- `gba_sound`: `Apu` for the four old channels, plus the two sample queues.
- `gba_cart`: the header, SRAM, Flash 64K/128K and EEPROM 512 B/8 K. The save
  chip is found by the name the game's library left in the ROM.
- `gba_clock`: the S-3511A clock behind three pins at 0x080000C4. What its
  registers read as is copied into the ROM image when it changes, so ROM reads
  need no check. It counts emulated time, and catches up on real time when a
  battery file is loaded.
- `gba_bios`: the BIOS functions (halts and waits, arithmetic, copies,
  decompressors, affine sets, RAM reset). `Gba::new(cart)` uses these and
  starts after the BIOS hand-off; `Gba::with_bios(cart, image)` runs a real
  image.
- `save`/`load` use magic `EZGBAST03`.

## Scope

Game Boy and Game Boy Color: MBC1, MBC2, MBC3 (with RTC) and MBC5, DMG and
CGB palettes, CGB double speed, WRAM banking, OAM DMA and HDMA, the serial port
with nothing connected, the joypad. Game Boy Advance: all of the above. Not
modelled: the Super Game Boy, link cables, the OAM bug, dot-exact PPU timing,
and Game Boy Advance sensors and rumble. Unsupported
mappers fail at load.
