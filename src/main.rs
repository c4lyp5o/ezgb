//! ezgb: Game Boy, Game Boy Color and Game Boy Advance emulator CLI.

use std::path::Path;

use ezgb::cartridge::{Cartridge, CgbSupport};
use ezgb::cheat::Cheats;
use ezgb::cli::{Options, System};
use ezgb::console::{Console, unix_time};
use ezgb::frame::Frame;
use ezgb::gba::{Gba, GbaCart};
use ezgb::machine::Machine;
use ezgb::romzip;

fn main() {
    let code = match run() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("ezgb: {e}");
            1
        }
    };
    std::process::exit(code);
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // A window build with no arguments (a double-click) opens the launcher.
    let bare = args.is_empty() && cfg!(feature = "window");
    let opts = Options::parse(args)?;
    if opts.ui || bare {
        #[cfg(all(windows, feature = "window"))]
        hide_own_console();
        #[cfg(feature = "window")]
        return ezgb::ui::app::run(opts.rom.as_deref());
        #[cfg(not(feature = "window"))]
        return Err("this build has no window support; rebuild with `--features window`".into());
    }
    let rom = match &opts.rom {
        Some(p) => p.clone(),
        None => return Err("no ROM given (--rom <PATH>)".to_string()),
    };
    let bytes = romzip::read(&rom)?;
    let mut game = if romzip::is_gba(&rom, &bytes) { load_gba(&opts, &rom, &bytes)? } else { load_gb(&opts, &rom, &bytes)? };

    let mut cheats = Cheats::new(game.is_gba());
    for code in &opts.cheats {
        cheats.add(code, "").map_err(|e| format!("--cheat {code}: {e}"))?;
    }
    game.set_cheats(&cheats.codes());

    let say = |text: String| {
        if !opts.quiet {
            eprintln!("ezgb: {text}");
        }
    };
    if let Some(path) = &opts.load_ram {
        match std::fs::read(path) {
            Ok(data) => game.load_battery(&data, unix_time()).map_err(|e| format!("{}: {e}", path.display()))?,
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        }
    }
    if let Some(path) = &opts.load_state {
        let data = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        game.load(&data)?;
        say(format!("loaded state {}", path.display()));
    }

    if opts.window {
        let fps = opts.fps.unwrap_or(ezgb::pace::GB_FPS);
        ezgb::present::run_window(&mut game, opts.frames, opts.scale, fps, opts.filter)?;
    } else {
        game.set_capture(opts.wav.is_some());
        for _ in 0..opts.frames.max(1) {
            game.run_frame();
        }
        if let Some(path) = &opts.wav {
            let mut samples = Vec::new();
            game.drain_into(&mut samples);
            write_wav(path, &samples)?;
            say(format!("wrote {} ({} samples)", path.display(), samples.len() / 2));
        }
    }

    if let Some(path) = &opts.dump {
        let frame = Frame::from_pixels(game.frame().to_vec(), game.size().0, game.frames_run());
        frame.write_filtered_png(path, opts.dump_scale, opts.filter)?;
        say(format!("wrote {}", path.display()));
    }
    if let Some(path) = &opts.save_state {
        write(path, &game.save(), "state ", &say)?;
    }
    if let Some(path) = &opts.save_ram {
        write(path, &game.battery(unix_time()).unwrap_or_default(), "", &say)?;
    }
    if let Console::Gb(m) = &game
        && !m.serial_out.is_empty()
    {
        // What a game sent down the link port, as text.
        let text = String::from_utf8_lossy(&m.serial_out);
        if opts.quiet {
            print!("{text}");
        } else {
            eprintln!("ezgb: serial: {}", text.trim_end());
        }
    }
    say(format!("{} frame(s) emulated", game.frames_run()));
    Ok(())
}

fn write(path: &Path, data: &[u8], what: &str, say: &impl Fn(String)) -> Result<(), String> {
    std::fs::write(path, data).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    say(format!("wrote {what}{} ({} bytes)", path.display(), data.len()));
    Ok(())
}

fn load_gb(opts: &Options, rom: &Path, bytes: &[u8]) -> Result<Console, String> {
    let mut cart = Cartridge::from_image(bytes)?;
    match opts.system {
        System::Dmg => cart.cgb = CgbSupport::DmgOnly,
        System::Cgb => cart.cgb = CgbSupport::CgbEnhanced,
        System::Auto => {}
    }
    if !opts.quiet {
        eprintln!(
            "ezgb: {} ({}, {} bytes SRAM{})",
            rom.display(),
            cart.title,
            cart.sram.len(),
            if cart.battery { ", battery-backed" } else { "" },
        );
    }
    Ok(Console::Gb(Box::new(Machine::new(cart))))
}

fn load_gba(opts: &Options, rom: &Path, bytes: &[u8]) -> Result<Console, String> {
    let cart = GbaCart::from_image(bytes)?;
    if !opts.quiet {
        eprintln!(
            "ezgb: {} (GBA {}, {} bytes ROM, {} byte save)",
            rom.display(),
            cart.title,
            cart.rom.len(),
            cart.sram.len()
        );
    }
    let bios = match &opts.bios {
        Some(path) => {
            let bios = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            if bios.len() != 0x4000 {
                return Err(format!("{}: a BIOS image is 16384 bytes, this one {}", path.display(), bios.len()));
            }
            bios
        }
        None => Vec::new(),
    };
    Ok(Console::Gba(Box::new(Gba::with_bios(cart, bios))))
}

/// Write stereo i16 samples as a 44.1 kHz PCM WAV.
fn write_wav(path: &std::path::Path, samples: &[i16]) -> Result<(), String> {
    const RATE: u32 = ezgb::apu::SAMPLE_RATE;
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&2u16.to_le_bytes()); // stereo
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 4).to_le_bytes()); // byte rate
    out.extend_from_slice(&4u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, out).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Double-clicking the exe in Explorer gives it a console window; drop it so
/// only the launcher shows.
#[cfg(all(windows, feature = "window"))]
fn hide_own_console() {
    unsafe extern "system" {
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        fn FreeConsole() -> i32;
    }
    let mut ids = [0u32; 2];
    // SAFETY: plain kernel32 calls; the buffer holds `count` entries.
    unsafe {
        if GetConsoleProcessList(ids.as_mut_ptr(), ids.len() as u32) == 1 {
            FreeConsole();
        }
    }
}
