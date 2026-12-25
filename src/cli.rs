//! Hand-rolled argument parser. Zero dependencies; every flag is documented here.

use std::path::PathBuf;

pub const USAGE: &str = "\
ezgb — Game Boy, Game Boy Color and Game Boy Advance emulator written from scratch.

USAGE:
    ezgb --rom <PATH> [OPTIONS]

OPTIONS:
    --rom <PATH>        ROM image (.gb/.gbc/.gba, or a .zip holding one)
    --frames <N>        Frames to emulate (default 60; 0 = until the window is
                        closed)
    --dump <PATH>       Write the final frame as an RGB PNG
    --dump-scale <N>    Upscale the --dump picture 1-8 times (default 1)
    --filter <NAME>     Picture filter: nearest, scale2x, xbr, fsr, crt or ntsc
    --wav <PATH>        Write the sound as a stereo 44.1 kHz WAV
    --save-state <PATH> Write a snapshot of the whole machine at the end of the run
    --load-state <PATH> Resume from a snapshot instead of booting from reset
    --save-ram <PATH>   Save battery-backed cartridge RAM at exit
    --load-ram <PATH>   Load battery-backed cartridge RAM before reset
    --cheat <CODE>      Use a cheat code, 01FF16D0 (GameShark) or 0A1-B9F
                        (Game Genie), or for a .gba game 82001234:0063
                        (CodeBreaker) or 02001234:63 (an address). Can be
                        given again
    --bios <PATH>       Run a .gba game with this BIOS image (16 KiB) instead
                        of the built-in replacement
    --system <SYS>      Force the console: dmg, cgb or auto (default: auto,
                        from the cartridge header)
    --ui                Open the launcher (requires a `--features window` build)
    --window            Open a window (requires a `--features window` build)
    --scale <N>         Window integer scale, 1-8 (default 4)
    --fps <N>           Frame-rate cap; 59.7275 is the Game Boy's real speed
                        and 0 is no cap (default: no cap headless, real speed
                        with --window)
    --quiet             Suppress progress output
    --version, -V       Print the version
    --help, -h          Print this help
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum System {
    Auto,
    Dmg,
    Cgb,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub rom: Option<PathBuf>,
    pub frames: u64,
    pub dump: Option<PathBuf>,
    pub dump_scale: usize,
    pub filter: crate::video::Filter,
    pub wav: Option<PathBuf>,
    pub save_state: Option<PathBuf>,
    pub load_state: Option<PathBuf>,
    pub save_ram: Option<PathBuf>,
    pub load_ram: Option<PathBuf>,
    /// Read once it is known which console the game is for.
    pub cheats: Vec<String>,
    pub bios: Option<PathBuf>,
    pub system: System,
    pub ui: bool,
    pub window: bool,
    pub scale: u32,
    pub quiet: bool,
    pub fps: Option<f64>,
}

impl Options {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut o = Options {
            rom: None,
            frames: 60,
            dump: None,
            dump_scale: 1,
            filter: crate::video::Filter::Nearest,
            wav: None,
            save_state: None,
            load_state: None,
            save_ram: None,
            load_ram: None,
            cheats: Vec::new(),
            bios: None,
            system: System::Auto,
            ui: false,
            window: false,
            scale: 4,
            quiet: false,
            fps: None,
        };
        let mut it = args.into_iter().peekable();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--rom" => o.rom = Some(PathBuf::from(next(&mut it, "--rom")?)),
                "--frames" => {
                    o.frames = next(&mut it, "--frames")?
                        .parse()
                        .map_err(|_| "--frames needs a number".to_string())?
                }
                "--dump" => o.dump = Some(PathBuf::from(next(&mut it, "--dump")?)),
                "--dump-scale" => {
                    o.dump_scale = next(&mut it, "--dump-scale")?
                        .parse()
                        .map_err(|_| "--dump-scale needs a number".to_string())?
                }
                "--filter" => {
                    let v = next(&mut it, "--filter")?;
                    o.filter = crate::video::Filter::from_name(&v).ok_or_else(|| {
                        format!("unknown filter {v:?}; use nearest, scale2x, xbr, fsr, crt or ntsc")
                    })?;
                }
                "--wav" => o.wav = Some(PathBuf::from(next(&mut it, "--wav")?)),
                "--save-state" => o.save_state = Some(PathBuf::from(next(&mut it, "--save-state")?)),
                "--load-state" => o.load_state = Some(PathBuf::from(next(&mut it, "--load-state")?)),
                "--save-ram" => o.save_ram = Some(PathBuf::from(next(&mut it, "--save-ram")?)),
                "--load-ram" => o.load_ram = Some(PathBuf::from(next(&mut it, "--load-ram")?)),
                "--cheat" => o.cheats.push(next(&mut it, "--cheat")?),
                "--bios" => o.bios = Some(PathBuf::from(next(&mut it, "--bios")?)),
                "--system" => {
                    o.system = match next(&mut it, "--system")?.as_str() {
                        "auto" => System::Auto,
                        "dmg" => System::Dmg,
                        "cgb" => System::Cgb,
                        other => return Err(format!("unknown system {other:?}; use dmg, cgb or auto")),
                    };
                }
                "--window" => o.window = true,
                "--ui" => o.ui = true,
                "--scale" => {
                    o.scale = next(&mut it, "--scale")?
                        .parse()
                        .map_err(|_| "--scale needs a number".to_string())?;
                    if !(1..=8).contains(&o.scale) {
                        return Err("--scale must be between 1 and 8".into());
                    }
                }
                "--fps" => {
                    o.fps = Some(
                        next(&mut it, "--fps")?
                            .parse()
                            .map_err(|_| "--fps needs a number".to_string())?,
                    )
                }
                "--quiet" => o.quiet = true,
                "--version" | "-V" => {
                    println!("ezgb {}", env!("CARGO_PKG_VERSION"));
                    std::process::exit(0);
                }
                "--help" | "-h" => {
                    println!("{USAGE}");
                    std::process::exit(0);
                }
                other => return Err(format!("unknown option: {other}")),
            }
        }
        Ok(o)
    }
}

fn next(it: &mut std::iter::Peekable<impl Iterator<Item = String>>, flag: &str) -> Result<String, String> {
    it.next().ok_or_else(|| format!("{flag} needs a value"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::Filter;

    fn parse(line: &str) -> Result<Options, String> {
        Options::parse(line.split_whitespace().map(String::from))
    }

    #[test]
    fn filters_and_files_are_options() {
        let o = parse("--rom a.gb --filter xbr --load-ram in.sav --save-ram out.sav --bios b.bin").unwrap();
        assert_eq!(o.filter, Filter::Xbr);
        assert_eq!((o.load_ram, o.save_ram), (Some("in.sav".into()), Some("out.sav".into())));
        assert_eq!(o.bios, Some("b.bin".into()));
        assert_eq!(parse("--cheat 01FF16D0 --cheat 0A1-B9F").unwrap().cheats, ["01FF16D0", "0A1-B9F"]);
        assert!(parse("--filter hq9x").unwrap_err().contains("unknown filter"));
        assert!(parse("--system snes").is_err() && parse("--rom").is_err());
    }

    #[test]
    fn window_scales_are_limited() {
        assert!(parse("--scale 8").is_ok());
        assert!(parse("--scale 0").is_err() && parse("--scale 9").is_err());
    }
}
