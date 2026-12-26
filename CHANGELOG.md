# Changelog

## [Unreleased]

### Changed
- **Save states from before this version no longer load**, for both consoles.
  In-game saves do. A state now also refuses to load into another game.
- **Much faster.** Game Boy games run at more than twice the speed, and Game
  Boy Advance games at 14 to 70 times (measured on test ROMs; see
  DEVELOPER.md).
- **Files are named after the whole ROM file**, so `game.gb` and `game.gba`
  no longer share saves, states and cheats. In-game saves and cheats with the
  old names are still found.
- **Game Boy games fill the window**: the picture is three times its size,
  not two.
- On a gamepad the triggers rewind and fast-forward. In Game Boy games LB and
  RB still do.

### Added
- **Android app.** Touch controls, gamepads, the phone's own file picker,
  cheats, filters and one save state per game. The game starts where you left
  it.
- **Game Boy Advance games.** The processor, picture (tiles, bitmaps, sprites,
  windows, blending, mosaic), sound, timers, DMA, and SRAM, Flash and EEPROM
  saves. No BIOS file is needed; `--bios` uses your own.
- **Rewind, cheats and four save-state slots** for Game Boy Advance games too.
- **Cheat codes.** GameShark and Game Genie for Game Boy games, CodeBreaker
  and plain addresses for Game Boy Advance games. In the menu, or `--cheat` on
  the command line.
- **The cartridge clock goes on** while ezgb is closed, and is kept with the
  save, in Game Boy games and in Pokémon Ruby, Sapphire and Emerald.
- **Pictures in step with the screen** on displays at a multiple of 60 Hz.
- **Reset game** and **Quit** in the pause menu.
- `--filter` applies to `--dump` and `--window`; `--load-ram` works.

### Fixed
- **Buttons in Game Boy games**: held and released were swapped, and pressing
  one did not wake a sleeping game.
- **The window played no sound.**
- **Sound.** Every channel follows the chip: all of blargg's `dmg_sound` and
  `cgb_sound` tests pass. Pitch no longer drifts, high notes no longer
  whistle, and loud Game Boy Advance music is no rougher than on the console.
  Music starts at the right pitch, also on phones that take a lot of sound at
  once.
- **Pictures.** Sprite order, the window's own line counter, Game Boy Color
  map priorities and palettes, and the LY=LYC interrupt.
- **Game Boy Color** speed switch, memory banks, and HBlank and general DMA.
- **Timing.** Timer rates, the timer in double speed, the HALT bug, OAM DMA
  and the serial port.
- **MBC2 and MBC3 cartridges**: MBC2's built-in RAM, and the MBC3 clock.
- **Game Boy Advance speed.** Games ran at the wrong speed; memory and
  cartridge waits are now counted.
- An illegal instruction hangs the game, as on the console, not ezgb.
- **Menus.** Esc and **Controls** go back to the paused game.
- Zip files with a Game Boy game, or a Game Boy Advance game up to 32 MiB.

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
