# Changelog

## [Unreleased]

## [1.0.0] - 2026-12-27

First release: a Game Boy, Game Boy Color and Game Boy Advance emulator for
Windows, Linux, macOS and Android, written from scratch.

### Games

- Game Boy and Game Boy Color cartridges with an MBC1, MBC2, MBC3 or MBC5 chip,
  which is most of the licensed library. A game with another chip is refused,
  with a message that names its number.
- Game Boy Advance games with SRAM, Flash or EEPROM saves. No BIOS file is
  needed.
- `.gb`, `.gbc` and `.gba` files, or a `.zip` with one inside.
- The clock in a cartridge goes on while ezgb is closed, in Game Boy games and
  in Pokémon Ruby, Sapphire and Emerald.
- [DEVELOPER.md](https://github.com/c4lyp5o/ezgb/blob/master/DEVELOPER.md#which-games-run)
  has the details.

### Play

- **Computers:** a launcher with your recent games, a file browser, and menus
  that take the keyboard, the mouse or a gamepad.
- **Android** (8.0 or newer): touch controls, gamepads, and the game carries on
  where you left off. The picture follows the screen at 60 or 120 Hz, so
  scrolling stays even.
- Gamepads work without setup on Windows, Linux and Android.
- In-game saves are written within seconds. Save states freeze a game at any
  moment: four slots a game on computers, one on Android.
- Cheats: GameShark and Game Genie codes for Game Boy games, CodeBreaker codes
  and plain addresses for Game Boy Advance games, with a list for each game.
- Speed x2, x4 and x8. On computers, hold Tab for full speed and R to rewind up
  to 15 seconds.
- Picture filters: Scale2x, xBR, FSR 1, CRT and NTSC composite.
- Screenshots on computers.

### Accuracy

- Both processors pass their SingleStepTests vectors: 500,000 cases for the
  SM83 and 9,000 for the ARM7TDMI, 0 failed.
- All of blargg's processor, timing and sound tests pass; of the `oam_bug`
  tests, 2 of 8.
- The gba-tests for the processor, memory, BIOS functions and saves pass.

### Command line

- Run a game without a window and write its picture (PNG), sound (WAV), in-game
  save or save state. The same inputs give the same bytes. `ezgb --help` lists
  every option.

### Not there yet

- No sound and no gamepads on macOS.
- Encrypted Game Boy Advance cheat codes.
- Link cables, tilt and light sensors, and rumble.
- The timing within a line is not exact to the dot, which a few effects need.
