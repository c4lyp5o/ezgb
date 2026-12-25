# ezgb

ezgb plays Nintendo Game Boy and Game Boy Color games on your computer. It is
one small program with nothing else to install. You bring the games: ezgb does
not come with any.

[![CI](https://github.com/c4lyp5o/ezgb/actions/workflows/ci.yml/badge.svg)](https://github.com/c4lyp5o/ezgb/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

## What it does

- **Runs most of the Game Boy library.** ezgb has the cartridge chips (MBC1,
  MBC2, MBC3 and MBC5) behind most licensed games, in monochrome and colour.
  See [which games run](DEVELOPER.md#which-games-run).
- **Speeds games up.** Fast-forward at 2, 4 or 8 times normal speed, for the
  slow parts.
- **Keeps your progress.** In-game saves are kept as you play. Save states
  freeze the game at any moment.
- **Cheats.** Takes GameShark codes (`01FF16D0`) and Game Genie codes
  (`0A1-B9F`).
- **Rewinds.** Hold a key to go back up to 15 seconds.
- **Picture filters.** Sharp pixels, smoothed pixel art (Scale2x, xBR), AMD
  FSR 1, an old TV (CRT) or a composite cable (NTSC).
- **Keyboard, mouse or gamepad.** Xbox, PlayStation, Switch Pro and 8BitDo
  pads work without setup.

## Quick start

### What you need

- A computer with Windows 10 or 11, Linux, or macOS 11 or newer.
- A game: a ROM file (`.gb`, `.gbc` or `.gba`, or a `.zip` with one inside) of a game
  you own.

### 1. Get ezgb

Pick one:

- **[Windows](#windows)**
- **[Linux](#linux)**
- **[macOS](#macos)**

#### Windows

1. Open the [latest release](https://github.com/c4lyp5o/ezgb/releases/latest).
2. Download `ezgb-vX.Y.Z-windows-x86_64.zip`.
3. Right-click the zip, choose **Extract All**, then **Extract**.
4. Open the new folder and double-click `ezgb.exe`.

Windows may say *Windows protected your PC*, because ezgb is not signed by
Microsoft. Click **More info**, then **Run anyway**.

#### Linux

This gets the latest release for your PC, checks it and starts it:

```bash
VER=$(curl -fsSLI -o /dev/null -w '%{url_effective}' https://github.com/c4lyp5o/ezgb/releases/latest | sed 's|.*/v||')
NAME=ezgb-v${VER}-linux-$(uname -m | sed 's/aarch64/arm64/')
curl -fsSLO https://github.com/c4lyp5o/ezgb/releases/download/v$VER/$NAME.tar.gz
curl -fsSLO https://github.com/c4lyp5o/ezgb/releases/download/v$VER/SHA256SUMS
grep " $NAME.tar.gz\$" SHA256SUMS | sha256sum -c
tar xzf $NAME.tar.gz
./$NAME/ezgb --ui
```

You should see `ezgb-v….tar.gz: OK`, then the ezgb window.

Sound plays through your desktop's own player (`pacat`, `pw-cat` or `aplay`),
which most desktops already have.

#### macOS

This gets the latest release for your Mac, checks it and starts it:

```bash
VER=$(curl -fsSLI -o /dev/null -w '%{url_effective}' https://github.com/c4lyp5o/ezgb/releases/latest | sed 's|.*/v||')
NAME=ezgb-v${VER}-macos-$(uname -m)
curl -fsSLO https://github.com/c4lyp5o/ezgb/releases/download/v$VER/$NAME.tar.gz
curl -fsSLO https://github.com/c4lyp5o/ezgb/releases/download/v$VER/SHA256SUMS
grep " $NAME.tar.gz\$" SHA256SUMS | shasum -a 256 -c
tar xzf $NAME.tar.gz
./$NAME/ezgb --ui
```

You should see `ezgb-v….tar.gz: OK`, then the ezgb window. On macOS, ezgb
plays without sound for now.

### 2. Start a game

1. Click **Choose a game...**.
2. Go to the folder with your games: **Enter** opens a folder, **Backspace**
   goes up one.
3. Choose a `.gb`, `.gbc` or `.zip` file.

You should see the game's title screen. ezgb remembers the game, so next time
it is in the list.

Not working? See [Not working?](#not-working)

## Play

| Key | Does |
| --- | --- |
| Arrows | D-pad |
| X / Z | A / B |
| Enter / Backspace | Start / Select |
| Q / W | L / R (Game Boy Advance) |
| F | Speed: normal, x2, x4, x8 |
| Tab (hold) | Fast-forward, as fast as your computer goes |
| R (hold) | Rewind, up to 15 seconds |
| F5 / F9 | Quick save / quick load |
| F2 | Next picture filter |
| F12 | Screenshot |
| Esc or P | Menu |

Menus take the arrows, Enter and Esc, or the mouse. **Controls** in the menu
lists every key.

A gamepad works without setup. The D-pad or left stick moves. The bottom and
left buttons are B, the right and top buttons are A. Hold LB to rewind and RB
to fast-forward. **Back + Start** opens the menu. On a Game Boy Advance game
LB and RB are the console's L and R; fast-forward and rewind are the Tab and
R keys only.

## Speed up a game

Fast-forward makes the slow parts quick: walking, grinding, long intros.

1. Press **F**.
2. Press it again to go from x2 to x4, then x8, then back to normal.

You should see the speed in the status bar. Sound is off while the game runs
fast, and comes back at normal speed. Each game starts at normal speed.

## Save your progress

- **In-game saves.** Games that save on the cartridge save as they did on the
  console. ezgb writes the save within two seconds.
- **Save states** freeze the whole game at one moment. Open the menu and
  choose **Save state**. **Load state** goes back to it. There are four slots
  per game; F5 and F9 use slot 1.

## Use cheat codes

ezgb takes GameShark codes (`01FF16D0`: type `01`, then the byte, then the
address low byte first) and Game Genie codes (`0A1-B9F`, or the nine-digit
`DD2-103-ACB` with a compare byte). Look for codes for your exact game: a
Japanese or European version often needs other ones.

1. Open the menu and choose **Cheats...**, then **Add a code...**.
2. Type the code. If a cheat has several codes, put a `+` between them.
3. Give it a name if you like, after a space: `01FF16D0 Infinite lives`.
4. Press **Enter**.

You should see it in the list with an `[x]`: it is on. Choose it to switch it
off or on. **Remove a code...** deletes one. Each game keeps its own list, in
`~/.config/ezgb/cheats/`.

On the command line, give `--cheat` for each code.

A cheat can break a game, or end up in its save. Save a state first. If the
game misbehaves, switch the cheat off and load that state.

## Change the picture

Open the menu and choose **Filter**, or press **F2**.

| Filter | Looks like |
| --- | --- |
| Sharp pixels | The game as drawn: square pixels. The default. |
| Scale2x | Rounder diagonals, still sharp. |
| xBR smooth | Smooth curves with clean edges. The best fit for pixel art. |
| FSR 1 (AMD) | AMD FidelityFX Super Resolution 1. Soft on pixel art. |
| CRT | An old TV: scanlines and a slight glow. |
| NTSC composite | A composite cable: softer edges with the colour fringes Game Boy artists drew for. |

Filters look best at a large **Window size**.

## Where your files are

| | Windows | Linux and macOS |
| --- | --- | --- |
| Settings | `%LOCALAPPDATA%\ezgb\ui.conf` | `~/.config/ezgb/ui.conf` |
| In-game saves | `%LOCALAPPDATA%\ezgb\saves\` | `~/.config/ezgb/saves/` |
| Save states | `%LOCALAPPDATA%\ezgb\states\` | `~/.config/ezgb/states/` |
| Cheats | `%LOCALAPPDATA%\ezgb\cheats\` | `~/.config/ezgb/cheats/` |
| Screenshots | `%LOCALAPPDATA%\ezgb\screens\` | `~/.config/ezgb/screens/` |

## Not working?

| You see | Do this |
| --- | --- |
| *Windows protected your PC* | Click **More info**, then **Run anyway**. ezgb is not signed by Microsoft. |
| macOS says ezgb *cannot be opened* | You downloaded it with a browser. Run `xattr -d com.apple.quarantine ezgb` in the ezgb folder, or use the commands in [macOS](#macos). |
| *unsupported cartridge mapper 0x..* | The game uses a cartridge chip ezgb does not have yet. See [which games run](DEVELOPER.md#which-games-run). |
| *ROM header checksum mismatch* | The file is not a Game Boy ROM, or it is damaged. Get a clean copy. |
| *zip: no .gb, .gbc or .gba file inside* | The zip has no Game Boy or Game Boy Advance ROM in it. Check what is in it. |
| A `.gba` file shows a black screen or wrong picture | The Game Boy Advance core runs the arm/thumb/memory/save/unsafe test ROMs, tile modes 0-2, bitmap modes 3-5, OBJ sprites, DMA, timers, the legacy sound channels and the FIFO Direct Sound, and the window front end runs `.gba` games. Still missing: windows, blending, mosaic, Flash EEPROM protocol beyond the common commands, and the ARM7TDMI prefetch pipeline. Use the command line (`ezgb --rom game.gba --frames 600 --dump out.png`) if the window shows nothing. |
| *No sound: none of pacat, pw-cat, aplay works here* (Linux) | Install your desktop's sound tools, for example `sudo apt install pulseaudio-utils`. |
| The game runs slowly | Choose **Sharp pixels**, or a smaller **Window size**. |

Still stuck? [Open an issue](https://github.com/c4lyp5o/ezgb/issues) with the
message you see.

## How it works

ezgb is written from scratch in Rust: the console's processor, its picture
and sound chips, and its own menus. [DEVELOPER.md](DEVELOPER.md) covers
building from source, the command line, how the parts fit together and how
accurate ezgb is.

## Licence

MIT. See [LICENSE](LICENSE). The FSR 1 and xBR filters are ports of
MIT-licensed code; their notices are in [THIRD_PARTY.md](THIRD_PARTY.md).
