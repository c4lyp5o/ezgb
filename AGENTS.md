# AGENTS.md

Guidance for AI coding agents working on ezgb, one of the ez* apps. Humans:
[DEVELOPER.md](DEVELOPER.md) has the same commands with more context.

## Ground rules

1. **No commits, pushes, PRs, tags, releases or deploys without the owner's explicit OK.** Patch, test, report.
2. **Never print, log or commit secrets.** No keys, passwords or tokens in code, fixtures, logs or commit messages.
3. **Never report a check as passing unless you ran it.** Quote the real output; a skipped check is not a pass.
4. **Never commit a game ROM**, or a picture, sound or save state made from one. Tests build their own tiny ROM images.
5. **Prove a regression test catches the bug.** Undo the fix, watch the test fail, restore it.

## Branches and releases

- `development` is the integration branch; `master` is released code. Branch from `development` (`feat/…`, `fix/…`, `chore/…`). There is no `main`, `dev` or `staging`.
- Conventional Commits (`fix(ppu): …`) with a body that says why. User-visible changes get a line under `## [Unreleased]` in `CHANGELOG.md`.
- Release (only with the owner's OK): the steps in [DEVELOPER.md](DEVELOPER.md#release). The version lives in `Cargo.toml`.

## This repo

- Rust, edition 2024. `src/` is one crate (library and `ezgb` program), modules per hardware block; only `machine` connects them.
- The gate, before every commit:

  ```bash
  cargo test && cargo test --features window
  cargo clippy --all-targets -- -D warnings && cargo clippy --all-targets --features window -- -D warnings
  ```

- The default build is headless with no GUI dependencies; the window is behind `--features window`. Keep it that way.
- A cartridge with an unsupported mapper (anything but MBC1/2/3/5) is refused at load with a message naming the chip; never run it with the wrong banks.
- Timing is scanline-driven, not dot-exact. Mid-line register writes are quantised to the CPU cycle that made them. Dot-exact PPU timing and the OAM-corruption bug are deliberate, open decisions; don't change the model without the owner.
- CPU accuracy changes must keep the SingleStepTests SM83 vectors at 0 failed (sample 2,000 cases in the fixture; `EZGB_SM83_BIN` for all 500,000) and the save-state round trip byte-identical.
- The Game Boy Advance core is `src/arm7.rs` (ARM7TDMI, checked against the SingleStepTests ARM7TDMI sample in `tests/arm7_sst.rs`) and `src/gba.rs` (bus, memory map, timers, PPU modes 0/3/4, SWI HLE, save states). `.gba` files load through both the CLI and the window UI (`Running::Gba`): 240x160 doubled into the 512x448 surface, keyboard/gamepad keys via `Gba::set_buttons` (KEYINPUT active low). Cheats are Game Boy only. The `gba-tests` ROMs are the gate: `arm.gba`, `thumb.gba` and `memory.gba` must print "All tests passed"; `bios.gba` needs a real 16 KiB BIOS image.
- The app is named `ezgb`, lowercase, in UI and docs.
- Docs follow the ez writing style: talk to "you", task-titled sections, numbered steps that start with a verb, "You should see …", troubleshooting as a table. `README.md` is for players; build, internals and measurements go in `DEVELOPER.md`.

## Cheats and input notes

- Cheats: `src/cheat.rs` (GameShark / Game Genie). `Machine::set_cheats` applies them before every frame; a Game Genie code patches ROM reads with a compare check and never mutates the cartridge. Per-game lists live under `~/.config/ezgb/cheats/<rom>.cheats` (not next to the ROM).
- `--load-ram` loads the battery file before boot for Game Boy and Game Boy Advance ROMs; GBA requires a matching save size.
- `Gba::set_buttons` sets KEYINPUT active low; the window UI drives both systems through `Running::{Gb,Gba}` in `src/ui/app.rs` (the pad bits differ: GB `button::*` in a `u8`, GBA `gba::key::*` in a `u16`).
