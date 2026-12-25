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
  (cd android && cargo test && cargo clippy --all-targets -- -D warnings && cargo clippy --target aarch64-linux-android -- -D warnings)
  ```

- The default build is headless with no GUI dependencies; the window is behind `--features window`. Keep it that way. `ui` itself is always built: the Android app uses its drawing, settings and sound.
- A cartridge with an unsupported mapper (anything but MBC1/2/3/5) is refused at load with a message naming the chip; never run it with the wrong banks.
- Timing is scanline-driven, not dot-exact. Mid-line register writes are quantised to the CPU cycle that made them. Dot-exact PPU timing and the OAM-corruption bug are deliberate, open decisions; don't change the model without the owner.
- CPU accuracy changes must keep the SingleStepTests SM83 vectors at 0 failed (sample 2,000 cases in the fixture; `EZGB_SM83_BIN` for all 500,000) and the save-state round trip byte-identical.
- The Game Boy Advance core: `arm7` (ARM7TDMI, checked by `tests/arm7_sst.rs`; `EZGB_ARM7_BIN` for a full fixture), `gba` (bus, timers, DMA, frame loop), `gba_ppu`, `gba_sound`, `gba_bios` (the BIOS functions without a BIOS), `gba_cart` and `gba_clock`. The `gba-tests` ROMs are the gate: `arm`, `thumb`, `memory`, `bios` and `save/*` must print "All tests passed".
- The front ends (command line, window, Android) talk to `Console` (`src/console.rs`), never to `Machine` or `Gba`. A pad is `Pad`, the ten bits of `gba::key`; `gb_pad` narrows it for a Game Boy.
- `android/` is its own Cargo workspace. `android/src/app.rs` has no Android in it, so test there. Build the APK with Gradle (see DEVELOPER.md).
- Speed claims come from `cargo run --release --example bench`; compare with the old build side by side, at the same frame count.
- The app is named `ezgb`, lowercase, in UI and docs.
- Docs follow the ez writing style: talk to "you", task-titled sections, numbered steps that start with a verb, "You should see …", troubleshooting as a table. `README.md` is for players; build, internals and measurements go in `DEVELOPER.md`.

## Cheats and input notes

- Cheats: `src/cheat.rs` (GameShark and Game Genie for a Game Boy; CodeBreaker and plain addresses for a Game Boy Advance). `Console::set_cheats` applies them before every frame; a Game Genie code patches ROM reads with a compare check and never mutates the cartridge.
- Files: `~/.config/ezgb/{saves,states,screens,cheats}/<whole ROM file name>…`, never next to the ROM. Saves and cheats under the older `<stem>` names are still read.
- `Console::battery` includes a cartridge's clock with the time it was saved; `load_battery` moves the clock on.
- `--load-ram` loads the battery file before boot for both consoles; a Game Boy Advance save must have the matching size.
