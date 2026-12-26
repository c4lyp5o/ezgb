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
./target/release/ezgb
```

`ezgb --ui --rom my-game.gb` starts a game straight away.

Sound on Windows goes through WASAPI (`cpal`). On Linux it is piped to
`pacat`, `pw-cat` or `aplay`, so nothing is linked for it. macOS has no sound
yet. Android plays through `cpal`.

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
`--window` opens a plain game window without menus.

`--bios gba_bios.bin` runs a `.gba` game on a real 16 KiB BIOS image instead of
the built-in replacement (`gba_bios`).

### Android

You need the Android SDK with NDK 27, JDK 17 or newer, Gradle 8.14 and
[cargo-ndk](https://github.com/bbqsrc/cargo-ndk).

1. Add the Android targets and cargo-ndk:

   ```bash
   rustup target add aarch64-linux-android x86_64-linux-android
   cargo install cargo-ndk --locked
   ```

2. Build the APK:

   ```bash
   cd android
   gradle assembleRelease
   ```

You should see `BUILD SUCCESSFUL`. The APK is
`android/app/build/outputs/apk/release/app-release.apk`. Gradle runs cargo-ndk
first, for 64-bit Arm phones and x86_64 emulators.

The APK is signed with your own key when `android/keystore.properties`
exists. It names the key file and its passwords, one per line:
`storeFile=/home/you/keys/upload.jks`, `storePassword=…`, `keyAlias=…`,
`keyPassword=…`. Without it the APK is signed with your debug key. Git
ignores both files.

### Command line

| Option | Does |
| --- | --- |
| `--rom PATH` | The ROM image (`.gb`, `.gbc` or `.gba`), or a `.zip` holding one |
| `--frames N` | Frames to emulate (default 60; 0 = until the window is closed) |
| `--dump PATH` | Write the final frame as an RGB PNG |
| `--dump-scale N` | Upscale the `--dump` picture 1-8 times (default 1) |
| `--filter NAME` | Picture filter for `--window` and `--dump`: `nearest`, `scale2x`, `xbr`, `fsr`, `crt` or `ntsc` |
| `--ui` | Open the launcher with a ROM browser, pause menu and game window. A window build with no arguments opens it too |
| `--window` | Open the simple picture-only window (needs `--features window`) |
| `--scale N` | Window integer scale, 1-8 (default 4) |
| `--fps N` | Frame-rate cap; 59.7275 is the console's real speed, 0 is no cap |
| `--wav PATH` | Write the sound as a stereo 44,100 Hz WAV |
| `--save-state PATH` | Write a save state after the last frame |
| `--load-state PATH` | Load a save state before running (the ROM must match) |
| `--save-ram PATH` | Write the battery save after the last frame |
| `--load-ram PATH` | Load a battery save before reset |
| `--cheat CODE` | Use a cheat code: `01FF16D0`, `0A1-B9F`, or for a `.gba` game `82001234:0063` or `02001234:63`. Can be given again |
| `--bios PATH` | Run a `.gba` game with this BIOS image (16 KiB) instead of the built-in replacement |
| `--system SYS` | Force the console: `dmg`, `cgb` or `auto` (default) |
| `--quiet` | Suppress progress output |
| `--version`, `-V` | Print the version |

## Test

```bash
cargo test
cargo test --features window
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --features window -- -D warnings
```

The Android app's logic is plain Rust and its tests run on any computer:

```bash
cd android
cargo test
cargo clippy --all-targets -- -D warnings
cargo clippy --target aarch64-linux-android -- -D warnings
```

CI runs the first four on Linux, Windows and macOS, and the Android ones on
Linux. The tests build their own tiny ROM images, so no game is needed. Never commit
a game ROM, or a picture or sound made from one.

The CPU gate runs a sample of the
[SingleStepTests SM83](https://github.com/SingleStepTests/sm83) vectors from
`tests/data/sm83_sample.bin` (2,000 cases, every legal opcode). Point
`EZGB_SM83_BIN` at the full fixture (`tools/sm83_to_bin.py` builds it from the
JSON suite) to run all 500,000:

```bash
EZGB_SM83_BIN=sm83_full.bin cargo test --release --test cpu_sst
```

The Game Boy Advance's processor has the same: a sample of 900 cases in
`tests/data`, and `EZGB_ARM7_BIN` for a larger fixture
(`cargo test --release --test arm7_sst`).

## How the code fits together

This is the short version. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) has
what each part promises the others.

`src/` is one crate: the library (`ezgb::…`) and the `ezgb` program.

| Module | Holds |
| --- | --- |
| `console` | `Console`: a Game Boy or a Game Boy Advance, as the front ends see it |
| `cartridge` | The header, the MBC1/2/3/5 bank controllers, battery RAM, the clock, CGB flag |
| `cpu` | The Sharp SM83, through a small `Bus` trait |
| `ppu` | The picture chip: registers, VRAM, OAM, palettes, a line at a time |
| `apu` | The sound chip: two pulse channels, wave, noise, the frame sequencer. The Game Boy Advance uses it too |
| `blip` | Sound output: band-limited steps, so square waves do not whistle, at 44.1 kHz |
| `machine` | The CPU's address bus, timer, serial port, DMA, interrupts |
| `arm7` | The Game Boy Advance's ARM7TDMI, through an `ArmBus` trait |
| `gba` | Its bus: memory map, wait states, timers, DMA, interrupts, the frame loop |
| `gba_ppu`, `gba_sound` | Its picture, a line at a time, and its two sample queues |
| `gba_bios` | What the BIOS functions do, for when there is no BIOS image |
| `gba_cart` | Its cartridge: ROM, SRAM, Flash and EEPROM |
| `gba_clock` | The clock some of them have (S-3511A) |
| `cheat` | GameShark, Game Genie and CodeBreaker codes, and a game's list of them |
| `dispatch` | A macro that makes one function per opcode, so decoding is done when compiling |
| `romzip` | Reading a ROM file, plain or from a zip (its own DEFLATE decoder and CRC-32) |
| `state`, `rewind` | Save states, and the snapshots rewind steps back through |
| `frame`, `present`, `fb` | The finished picture, the plain window, and the `0x00RRGGBB` surface menus draw on |
| `video` | Picture filters, on the CPU across threads |
| `pace` | Holding the game to a frame rate or to the screen's refresh, and the fast-forward speeds |
| `ui` | The menus and front end: `font`, `draw`, `widgets`, `config`, `audio`, `pad`; `gamepad` and `app` behind `--features window` |

Each chip owns its state; only `machine` connects them. The CPU bus is a trait
so CPU tests can use a fake bus.

`android/` is a separate Cargo workspace and Gradle project.
`android/src/app.rs` is the whole app as a state machine with no Android in
it: touch, keys and file picks go in, a picture and sound come out. `layout`
places the touch buttons, `overlay` draws them, `store` keeps files, and
`platform` is the Android side (event loop, window, sound). `EzActivity.java`
adds full screen, the file picker and the Back button.

### Timing

The Game Boy counts T-cycles: 4 per CPU machine cycle (2 in CGB double speed).
The PPU advances 456 dots per line, 154 lines per frame. The CPU's cycles pile
up until the next moment something can happen (a timer overflow, a change of
PPU mode), and only then do the other parts catch up. The APU catches up when
one of its registers is used, or at the end of a frame.

A line is drawn whole, when its drawing starts. A game that changes the scroll
from a LYC interrupt a few dots into a line sees it one line later than on the
console.

The Game Boy Advance counts CPU cycles the same way, with the wait states of
each part of memory and the cartridge's read-ahead buffer. A line is drawn at
the start of its HBlank.

### Save states

`Machine::save()` returns a versioned blob (`EZGBST002`; `Gba::save()`
`EZGBAST03`). It starts with a
fingerprint of the ROM, so a state never loads into another game. The ROM
itself is not stored. `Machine::load()` checks everything it reads and refuses
truncated or foreign data.

## Which games run

Games run when ezgb has their cartridge's mapper: 0 (ROM only), 1 (MBC1),
2 (MBC2), 3 (MBC3 with RTC) and 5 (MBC5). Together they cover most of the
licensed Game Boy and Game Boy Color library. Any other mapper is refused when
the game loads, with its number in the message.

Game Boy Advance games run with SRAM, Flash (64 and 128 KiB) and EEPROM saves.
The clock of Pokémon Ruby, Sapphire and Emerald works; it runs on UTC, and the
save file ends with the 16 bytes mGBA adds for it. Tilt and light sensors and
rumble are not there yet.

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
| blargg dmg_sound | 12 / 12 |
| blargg cgb_sound | 12 / 12 |
| blargg oam_bug | 2 / 8 |

Game Boy Advance, checked against the community
[gba-tests](https://github.com/jsmolka/gba-tests) ROMs:

| Suite | Passes |
| --- | --- |
| gba-tests arm | all tests passed |
| gba-tests thumb | all tests passed |
| gba-tests memory | all tests passed |
| gba-tests ppu | visual (hello, shades, stripes) |
| gba-tests save (none, SRAM, Flash 64K and 128K) | all tests passed |
| gba-tests bios, unsafe, nes | all tests passed, without a BIOS image |
| SingleStepTests ARM7TDMI | 9,000 / 9,000 |

`oam_bug` needs the PPU's OAM corruption bug, which a scanline renderer does
not model. Games rarely depend on it.

## Speed

Frames a second on one core of a small cloud server, without a window. A
console makes 60.

| Test ROM | Frames | Frames a second |
| --- | --- | --- |
| blargg cpu_instrs | 3,000 | 3,571 |
| blargg dmg_sound | 3,000 | 6,000 |
| gba-tests shades | 100 | 3,333 |
| gba-tests arm | 100 | 2,500 |
| gba-tests nes | 100 | 625 |

Six games, their first seconds from power on:

| Game | Frames | Frames a second |
| --- | --- | --- |
| Pokémon Red | 3,000 | 9,380 |
| Pokémon Crystal | 3,000 | 5,660 |
| Final Fantasy Tactics Advance | 400 | 548 |
| Pokémon FireRed | 400 | 465 |
| Pokémon Emerald | 400 | 392 |
| Super Mario Advance 4 | 400 | 513 |

Test ROMs draw little. The benchmark makes its own programs, with every
layer, 128 sprites and sound on:

```bash
cargo run --release --example bench
```

| Workload | Frames a second |
| --- | --- |
| Game Boy, busy / asleep until VBlank | 3,723 / 4,856 |
| Game Boy Color, busy / asleep | 3,596 / 4,589 |
| Game Boy Advance, four tile layers, ARM / Thumb code / asleep | 469 / 429 / 807 |
| Game Boy Advance, the same with windows and blending, asleep | 435 |
| Game Boy Advance, two turned layers and turned sprites, asleep | 680 |
| Game Boy Advance, a bitmap, asleep | 2,826 |

What made the difference:

| Change | Why |
| --- | --- |
| The other parts catch up at the next event, not after every instruction | Most instructions touch only the CPU |
| One function per opcode, made when compiling | Decoding happens once |
| Sleeping skips to the next event | Games sleep for much of a frame |
| Tiles and sprites eight dots at a time, clear dots as a colour of their own | No branch per dot to guess wrong |
| Layers without colour effects keep only the topmost dot | Eight dots fit in one operation |

## Release

1. Set the new version in `Cargo.toml` and `android/Cargo.toml`, then refresh
   the lockfiles:

   ```bash
   cargo update -p ezgb --offline
   (cd android && cargo update -p ezgb -p ezgb-android --offline)
   ```

2. If a dependency changed since the last release, write its licence texts
   anew: `python3 tools/crate_notices.py`.
3. In `CHANGELOG.md`, move what is under `## [Unreleased]` to a new
   `## [X.Y.Z] - YYYY-MM-DD` section. It becomes the release notes.
4. Build every platform without publishing: run the **release** workflow by
   hand from the Actions tab, or:

   ```bash
   gh workflow run release.yml --ref master
   ```

5. When it passes, tag and push:

   ```bash
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```

You should see a release with Windows, Linux (x86_64 and arm64), macOS (Arm and
Intel) and Android files, plus `SHA256SUMS`. The APK is signed with your key
when the four `ANDROID_…` secrets named in `release.yml` are set.
