# ezgb

ezgb plays Game Boy, Game Boy Color and Game Boy Advance games on your computer
or Android phone. It is one small program with nothing else to install. You
bring the games: ezgb does not come with any.

[![CI](https://github.com/c4lyp5o/ezgb/actions/workflows/ci.yml/badge.svg)](https://github.com/c4lyp5o/ezgb/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

## What it does

- **Runs most of the Game Boy library.** ezgb has the cartridge chips (MBC1,
  MBC2, MBC3 and MBC5) behind most licensed games, in monochrome and colour,
  and plays Game Boy Advance games without a BIOS file. See [which games run](DEVELOPER.md#which-games-run).
- **Speeds games up.** Fast-forward at 2, 4 or 8 times normal speed, for the
  slow parts.
- **Keeps your progress.** In-game saves are kept as you play. Save states
  freeze the game at any moment, and Android carries on where you left off.
- **Cheats.** Takes GameShark (`01FF16D0`) and Game Genie (`0A1-B9F`) codes,
  and CodeBreaker codes (`82001234:0063`) for Game Boy Advance games.
- **Rewinds.** Hold a key to go back up to 15 seconds (on a computer).
- **Picture filters.** Sharp pixels, smoothed pixel art (Scale2x, xBR), AMD
  FSR 1, an old TV (CRT) or a composite cable (NTSC).
- **Keyboard, mouse, gamepad or touch.** Xbox, PlayStation, Switch Pro and
  8BitDo pads work without setup (not on macOS yet).

## Quick start

### What you need

- A computer with Windows 10 or 11, Linux from 2022 or newer (such as Ubuntu
  22.04 or Debian 12; on arm64 from 2024, such as Ubuntu 24.04), or macOS 11 or
  newer; or an Android phone with Android 8.0 or newer.
- A game: a ROM file (`.gb`, `.gbc` or `.gba`, or a `.zip` with one
  inside) of a game you own.

### 1. Get ezgb

Pick one:

- **[Windows](#windows)**
- **[Linux](#linux)**
- **[macOS](#macos)**
- **[Android](#android)**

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
./$NAME/ezgb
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
./$NAME/ezgb
```

You should see `ezgb-v….tar.gz: OK`, then the ezgb window. On macOS, ezgb
has no sound and takes no gamepads for now.

#### Android

1. On your phone, open the
   [latest release](https://github.com/c4lyp5o/ezgb/releases/latest).
2. Tap `ezgb-vX.Y.Z-android.apk` to download it.
3. Open the download. If Android asks, allow your browser to install apps.
4. Tap **Install**, then **Open**.

### 2. Start a game

On a computer:

1. Click **Choose a game...**.
2. Go to the folder with your games: **Enter** opens a folder, **Backspace**
   goes up one.
3. Choose a `.gb`, `.gbc`, `.gba` or `.zip` file.

On Android:

1. Tap **+ Add a game...**.
2. Pick a `.gb`, `.gbc`, `.gba` or `.zip` file from your phone.

You should see the game's title screen. ezgb remembers the game, so next time
it is in the list.

Not working? See [Not working?](#not-working)

## Play

### On a computer

| Key | Does |
| --- | --- |
| Arrows | D-pad |
| X / Z | A / B |
| Enter | Start |
| Right Shift or Backspace | Select |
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
left buttons are B, the right and top buttons are A. Hold the left trigger to
rewind and the right one to fast-forward. LB and RB do the same in Game Boy
games; in Game Boy Advance games they are L and R. **Back + Start** opens the
menu.

### On Android

- **D-pad, A and B** play the game. Game Boy Advance games also get **L** and
  **R**. Touch between A and B to press both.
- **START** and **SELECT** are the console's own buttons.
- **>>** speeds the game up. Tap it again for x4, x8 and back to normal.
- **MENU**, or your phone's Back gesture, pauses the game.

A Bluetooth or USB gamepad works too, and the touch buttons hide while you use
it. Its triggers step the speed.

The first game you start shows **How to play**. It is in the menu if you want
it again.

## Speed up a game

Fast-forward makes the slow parts quick: walking, grinding, long intros.

1. Press **F** on a computer, or tap **>>** on Android.
2. Press or tap again to go from x2 to x4, then x8, then back to normal.

You should see the speed in the status bar (computer) or on the button
(Android). Sound is off while the game runs fast, and comes back at normal
speed. Each game starts at normal speed.

## Save your progress

- **In-game saves.** Games that save on the cartridge save as they did on the
  console. ezgb writes the save within a few seconds. A clock in the cartridge
  goes on while ezgb is closed.
- **Save states** freeze the whole game at one moment. Open the menu and
  choose **Save state**. **Load state** goes back to it. A computer has four
  slots per game; F5 and F9 use slot 1. Android has one per game.
- **Leaving Android keeps your place.** Next time, the game starts where you
  were.

## Use cheat codes

| Your game | Codes ezgb takes |
| --- | --- |
| Game Boy, Game Boy Color | GameShark (`01FF16D0`) and Game Genie (`0A1-B9F` or `DD2-103-ACB`) |
| Game Boy Advance | CodeBreaker (`82001234:0063`), or an address and its value (`02001234:63`) |

ezgb cannot read encrypted Game Boy Advance codes: GameShark, Action Replay,
and CodeBreaker lists that start with a `9` code. Look for codes for your
exact game: a Japanese or European version often needs other ones.

1. Open the menu and choose **Cheats**, then **Add a code...**.
2. Type the code. On Android you can paste it. If a cheat has several codes,
   put a `+` between them.
3. Give it a name if you like. On a computer, type it after the code:
   `01FF16D0 Infinite lives`.
4. Press **Enter**, or tap **Add**.

You should see it in the list with an `[x]`: it is on. Choose it to switch it
off or on. **Remove a code...** deletes one. Each game keeps its own list.

A cheat can break a game, or end up in its save. Save a state first. If the
game misbehaves, switch the cheat off and load that state.

## Change the picture

Open the menu and choose **Filter**, or press **F2** on a computer.

| Filter | Looks like |
| --- | --- |
| Sharp pixels | The game as drawn: square pixels. The default. |
| Scale2x | Rounder diagonals, still sharp. |
| xBR smooth | Smooth curves with clean edges. The best fit for pixel art. |
| FSR 1 (AMD) | AMD FidelityFX Super Resolution 1. Soft on pixel art. |
| CRT | An old TV: scanlines and a slight glow. |
| NTSC composite | A composite cable: softer edges with colour fringes. |

On a computer, filters look best at **Window size** 1024x896 or larger.

## Where your files are

| | Windows | Linux and macOS |
| --- | --- | --- |
| Settings | `%LOCALAPPDATA%\ezgb\ui.conf` | `~/.config/ezgb/ui.conf` |
| In-game saves | `%LOCALAPPDATA%\ezgb\saves\` | `~/.config/ezgb/saves/` |
| Save states | `%LOCALAPPDATA%\ezgb\states\` | `~/.config/ezgb/states/` |
| Cheats | `%LOCALAPPDATA%\ezgb\cheats\` | `~/.config/ezgb/cheats/` |
| Screenshots | `%LOCALAPPDATA%\ezgb\screens\` | `~/.config/ezgb/screens/` |

Each file is named after the whole ROM file, for example `game.gba.sav`.

Android keeps your games and saves inside the app. Uninstalling ezgb deletes
them.

## Not working?

| You see | Do this |
| --- | --- |
| *Windows protected your PC* | Click **More info**, then **Run anyway**. ezgb is not signed by Microsoft. |
| macOS says ezgb *cannot be opened* | You downloaded it with a browser. Run `xattr -d com.apple.quarantine ezgb` in the ezgb folder, or use the commands in [macOS](#macos). |
| *unsupported cartridge mapper 0x..* | The game uses a cartridge chip ezgb does not have yet. See [which games run](DEVELOPER.md#which-games-run). |
| *ROM header checksum mismatch* | The file is not a Game Boy ROM, or it is damaged. Get a clean copy. |
| *zip: no .gb, .gbc or .gba file inside* | The zip has no Game Boy or Game Boy Advance ROM in it. Check what is in it. |
| *not a Game Boy Advance ROM: file is too short* | The file is damaged or is something else. Get a clean copy. |
| *zip: the ROM inside is damaged (CRC mismatch)* | The zip is damaged. Copy it again. |
| *Not a ROM this can run* (Android) | The same as the rows above. ezgb does not keep the file. |
| *Not a code* | The code is for another kind of cheat device, or has a typing mistake: check for an O in place of a 0. See [Use cheat codes](#use-cheat-codes). |
| A cheat does nothing | The code is for another version of the game, or it only counts from the start: choose **Reset game**. |
| A save state no longer loads | It was made by an older ezgb. In-game saves still work. |
| A Game Boy Advance game hangs or draws wrong | If you have a BIOS file of your own, try it: `ezgb --rom game.gba --bios gba_bios.bin --window`. |
| Android: *App not installed* | An older ezgb signed with another key is on the phone. Uninstall it first. This deletes its saves. |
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
MIT-licensed code; their notices are in [THIRD_PARTY.md](THIRD_PARTY.md), and
those of the Rust libraries inside in
[THIRD_PARTY_CRATES.txt](THIRD_PARTY_CRATES.txt).

Game Boy, Game Boy Color and Game Boy Advance are trademarks of Nintendo. ezgb
has nothing to do with Nintendo.
