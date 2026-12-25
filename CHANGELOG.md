# Changelog

## [Unreleased]

### Added
- **Game Boy Advance window UI.** The window front end runs `.gba` games:
  the browser lists them, the 240x160 picture is doubled into the UI surface,
  keyboard and gamepad drive the A/B/Select/Start/L/R keys, save states and
  the battery file work, and `--window` works from the command line.
- **Cheat codes.** `src/cheat.rs` reads GameShark (`01FF16D0`, one byte
  written to RAM before every frame) and Game Genie codes (`0A1-B9F`, the
  nine-digit `DD2-103-ACB` with a compare byte too; decoded against the
  published Frohwein notes and the gbgenie reference). `Machine::set_cheats`
  applies them; a Game Genie code patches what the CPU reads from ROM,
  checking the compare byte, without modifying the cartridge.
- **Cheats in the window UI.** Pause menu **Cheats...**: scroll the list,
  switch a code on or off, **Add a code...** with a typed line
  (`01FF16D0 Infinite lives`), **Remove a code...**. Each game keeps its list
  in `~/.config/ezgb/cheats/<rom>.cheats`.
- **`--cheat <CODE>`** on the command line, repeatable.
- **Pause menu Reset and Quit**, and **Back to launcher** moves down.
- **`--filter`** now applies to `--dump` and `--window` (was parsed and
  ignored).
- **GBA keys.** `gba::key` and `Gba::set_buttons`: KEYINPUT is active low.
- **Game Boy Advance core.** `.gba` files now load and run: the ARM7TDMI in
  ARM and Thumb state, the GBA memory map and mirrors, timers, interrupt
  dispatch, a scanline PPU for modes 0-5 (tile and bitmap, OBJ sprites,
  windows WIN0/WIN1/OBJWIN+WINOUT, BLDCNT colour special effects, mosaic),
  DMA 0-3, the legacy sound channels and the FIFO Direct Sound, and HLE for
  the BIOS SWIs the test ROMs use (Div, Sqrt, CpuSet, CpuFastSet,
  VBlankIntrWait, and the LZ77/RL/Diff decompressors). Save states use the
  `EZGBAST02` format. Cartridge saves: SRAM, Flash 64K/128K (with chip-ID
  mode) and EEPROM 512B/8K (DMA3 bit-serial, promotes 512B → 8K).
- **ARM7TDMI SingleStepTests.** All 9000 sample vectors pass (ARM + Thumb):
  the prefetch queue, block-transfer writeback and user-bank rules, MSR/status
  transfer, register-shifted operand PC bias, misaligned halfword loads, the
  Booth multiply-carry model, and `r15` keep on a T-bit toggle.
- **`--rom x.gba`** on the command line, with `--frames`, `--dump`,
  `--save-state` / `--load-state`, `--save-ram` and `--load-ram` as for Game
  Boy ROMs.

### Fixed
- **`--load-ram` was parsed but never applied** for Game Boy ROMs; it now
  loads the battery file before boot (and works for `.gba` too, when the
  size matches).
- **A bare double-click with no arguments** opens the launcher, and the
  Windows console window is hidden like ezsnes.
- **The pause menu stayed on the launcher.** Opening the pause menu with Esc
  did not set the screen to `Paused`, so the next frame bounced to the
  launcher over the game. Fixed; the smoke test checks the game shows behind
  the menu.
- **The zip reader** now accepts Game Boy Advance ROMs up to 32 MiB (it was
  capped at 8 MiB, the Game Boy size).
- **Controls from the pause menu** closed to the launcher instead of back to
  the paused game.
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
