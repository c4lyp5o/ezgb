# Changelog

## [Unreleased]

### Added
- **Game Boy Advance core.** `.gba` files now load and run: the ARM7TDMI in
  ARM and Thumb state, the GBA memory map and mirrors, timers, interrupt
  dispatch, a scanline PPU for bitmap modes 0, 3 and 4, and HLE for the BIOS
  SWIs the test ROMs use (Div, Sqrt, CpuSet, CpuFastSet, VBlankIntrWait).
  Save states use the `EZGBAST01` format. Not there yet: the GBA sound
  channels, DMA transfers, OBJ rendering, cartridge save types other than
  the SRAM window, and the window UI for `.gba`.
- **`--rom x.gba`** on the command line, with `--frames`, `--dump`,
  `--save-state` / `--load-state` and `--save-ram` as for Game Boy ROMs.

### Fixed
- **CGB speed switch.** Writing `KEY1` now only arms the switch; `STOP`
  performs it. Previously the switch happened on the `KEY1` write and the
  CPU stayed stopped forever, so every CGB-enhanced test ROM that called
  `cpu_fast` hung.
- **CGB WRAM banking.** Bank 1 now maps at `$D000` instead of aliasing bank 0
  at `$C000`, which overwrote code copied to WRAM (the blargg stack at
  `$DFxx` corrupted the code it was running).
- **Timer frequency.** TAC value 2 now ticks every 64 T-cycles (bit 5) instead
  of 256, and value 3 every 256 instead of 16. This broke `mem_timing`.
- **HALT bug.** `HALT` with interrupts disabled and an interrupt already
  pending no longer stops the CPU; the next fetch does not advance the PC.
- **Double-speed timer.** In CGB double speed the divider/TIMA now run at the
  CPU clock (4 per machine cycle); the PPU and APU stay on the base clock.
- **APU registers.** NR13/NR23/NR33 now read `0xFF` (write-only), NR31 is
  length-load (read `0xFF`), and NR32 is the output level. Powering the APU
  off now clears the channel registers to zero, keeps wave RAM, and NR41
  stays writable while off.
- **Frame sequencer.** The step period is now 8,192 T-cycles (512 Hz), not
  512, which ran the length/envelope/sweep clocks 64× too fast.
- **Length load register.** Writing NR11 (length load) no longer flips the
  length-enable flag; only NRx4 bit 6 does.
- **Zip ROMs.** The reader now looks for `.gb`/`.gbc` images (it was still
  looking for SNES `.sfc`/`.smc` files from the ezsnes copy).

## [1.0.0] - 2026-12-24

First release.

### Added
- **Plays Game Boy and Game Boy Color games on Windows, Linux and macOS.** One
  program with nothing else to install.
- **Runs most of the licensed library.** MBC1, MBC2, MBC3 (with RTC) and MBC5
  cartridges, in monochrome and colour. `.gb` and `.gbc` files load, plain or
  zipped.
- **Fast-forward at x2, x4 or x8.** F on the keyboard, a shoulder button on a
  gamepad. Tab (or RB) still runs as fast as the computer goes while held.
- **Keeps your progress.** In-game saves are written within two seconds. Four
  save-state slots per game.
- **Rewind** up to 15 seconds: hold R, or LB on a gamepad.
- **Picture filters:** sharp pixels, Scale2x, xBR, AMD FidelityFX FSR 1, CRT
  and NTSC composite.
- **Easy to start.** A launcher with your recent games and a file browser.
  Gamepads work without setup.
- **Accurate where games look.** Every SM83 opcode with exact machine cycles,
  the HALT bug, CGB double speed (KEY1/STOP), WRAM banking, and timer timing.
  All 500,000 SingleStepTests SM83 vectors pass. blargg's `cpu_instrs`,
  `instr_timing`, `mem_timing`, `mem_timing-2`, `interrupt_time` and
  `halt_bug` suites pass in full.
- **Fast.** About 2,460 frames per second on one core without a window.
- **Runs without a window too.** Write a game's frames as PNG, its sound as
  WAV, and save states, from the command line. The same inputs give the same
  bytes.
