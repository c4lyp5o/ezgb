# ezgb developer guide

How to build ezgb, test it, find your way around the code and cut a release.
[README.md](README.md) is for players.

## Build from source

You need [Rust](https://rustup.rs), the current stable release. On Linux you
also need the window libraries:

```bash
sudo apt install pkg-config libx11-dev libxcursor-dev libxrandr-dev libxi-dev libxkbcommon-dev libwayland-dev
```

Build and start the game window:

```bash
cargo build --release --features window
./target/release/ezgb --ui
```

`--rom my-game.gb --ui` starts a game straight away.

Sound on Windows goes through WASAPI (`cpal`). On Linux it is piped to
`pacat`, `pw-cat` or `aplay`, so nothing is linked for it. macOS has no sound
yet. Android is not built yet.

### Without a window

The default build has no window and no GUI libraries. It runs a game for a
number of frames and writes what it made:

```bash
cargo build --release
./target/release/ezgb --rom my-game.gb --frames 600 --dump frame.png --wav sound.wav
```

The same inputs give the same bytes, every time. Save states work here too,
and a resumed run matches an uninterrupted one byte for byte:

```bash
./target/release/ezgb --rom my-game.gb --frames 10 --save-state s.state
./target/release/ezgb --rom my-game.gb --load-state s.state --frames 5 --dump out.png
```

`--filter xbr --dump-scale 4` writes the picture through a filter.
`--window` opens a plain game window without menus. `ezgb --help` lists every
option.

## Test

```bash
cargo test
cargo test --features window
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --features window -- -D warnings
```

The tests build their own tiny ROM images, so no game is needed. Never commit
a game ROM, or a picture or sound made from one.

The CPU gate runs a sample of the
[SingleStepTests SM83](https://github.com/SingleStepTests/sm83) vectors from
`tests/data/sm83_sample.bin` (2,000 cases, every legal opcode). Point
`EZGB_SM83_BIN` at the full fixture (`tools/sm83_to_bin.py` builds it from the
JSON suite) to run all 500,000:

```bash
EZGB_SM83_BIN=sm83_full.bin cargo test --release --test cpu_sst
```

## How the code fits together

`src/` is one crate: the library (`ezgb::…`) and the `ezgb` program.

| Module | Holds |
| --- | --- |
| `cartridge` | The header, the MBC1/2/3/5 bank controllers, battery RAM, CGB flag |
| `cpu` | The Sharp SM83, through a small `Bus` trait |
| `ppu` | The picture chip: registers, VRAM, OAM, palettes, a line at a time |
| `apu` | The sound chip: two pulse channels, wave, noise, the frame sequencer, 44.1 kHz output |
| `machine` | The CPU's address bus, timer, serial port, DMA, interrupts |
| `romzip` | Reading a ROM file, plain or from a zip (its own DEFLATE decoder and CRC-32) |
| `state`, `rewind` | Save states, and the snapshots rewind steps back through |
| `frame`, `present`, `fb` | The finished picture, the plain window, and the `0x00RRGGBB` surface menus draw on |
| `video` | Picture filters, on the CPU across threads |
| `pace` | Holding the game to a frame rate, and the fast-forward speeds |
| `ui` | The menus and front end: `font`, `draw`, `widgets`, `config`, `audio`, `pad`, `gamepad`, and `app` behind `--features window` |

Each chip owns its state; only `machine` connects them. The CPU bus is a trait
so CPU tests can use a fake bus.

### Timing

The machine steps in T-cycles: 4 per CPU machine cycle (2 in CGB double
speed). The PPU advances 456 dots per line, 154 lines per frame. The APU
counts the same T-cycles and emits samples at 44.1 kHz through a Q16
accumulator, so audio never drifts against video.

### Save states

`Machine::save()` returns a versioned blob (`EZGBST001`). It starts with a
fingerprint of the ROM, so a state never loads into another game. The ROM
itself is not stored. `Machine::load()` checks everything it reads and refuses
truncated or foreign data.

## Which games run

Games run when ezgb has their cartridge's mapper: 0 (ROM only), 1 (MBC1),
2 (MBC2), 3 (MBC3 with RTC) and 5 (MBC5). Together they cover most of the
licensed Game Boy and Game Boy Color library. Any other mapper is refused when
the game loads, with its number in the message.

### Accuracy

ezgb is checked against the community blargg test ROMs
([gb-test-roms](https://github.com/retrio/gb-test-roms)) and the
SingleStepTests vectors:

| Suite | Passes |
| --- | --- |
| SingleStepTests SM83 (every legal opcode) | 500,000 / 500,000 |
| blargg cpu_instrs (individual) | 11 / 11 |
| blargg instr_timing | 1 / 1 |
| blargg mem_timing | 3 / 3 |
| blargg mem_timing-2 | 3 / 3 |
| blargg interrupt_time | 1 / 1 |
| blargg halt_bug | 1 / 1 |
| blargg dmg_sound | 6 / 10 |
| blargg cgb_sound | 8 / 11 |
| blargg oam_bug | 1 / 8 |

Game Boy Advance, checked against the community
[gba-tests](https://github.com/jsmolka/gba-tests) ROMs:

| Suite | Passes |
| --- | --- |
| gba-tests arm | all tests passed |
| gba-tests thumb | all tests passed |
| gba-tests memory | all tests passed |
| gba-tests ppu | visual (hello, shades, stripes) |
| gba-tests save | not run yet |
| gba-tests bios | needs the real 16 KiB BIOS image (SWI HLE cannot fake its instruction words) |
| SingleStepTests ARM7TDMI (sample, 900 cases) | 858 / 900 |

The sound ROMs that fail are the hardware's quirky corners (sweep calculation
quirks, extra length clocking, wave RAM while a sample is being fetched), and
`oam_bug` needs the PPU's OAM corruption bug, which a scanline renderer does
not model. Games rarely depend on them.

## Speed

About 2,460 frames per second on one core without a window (release build,
`cpu_instrs` ROM, with WAV and PNG output), so 60 frames leave plenty of room.

## Release

1. Set the new version in `Cargo.toml`, then refresh the lockfile:

   ```bash
   cargo update -p ezgb --offline
   ```

2. In `CHANGELOG.md`, move what is under `## [Unreleased]` to a new
   `## [X.Y.Z] - YYYY-MM-DD` section. It becomes the release notes.
3. Build every platform without publishing: run the **release** workflow by
   hand from the Actions tab, or:

   ```bash
   gh workflow run release.yml --ref master
   ```

4. When it passes, tag and push:

   ```bash
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```

You should see a release with Windows, Linux (x86_64 and arm64) and macOS (Arm
and Intel) files, plus `SHA256SUMS`.
