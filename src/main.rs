//! ezgb: Game Boy emulator CLI.



use ezgb::cli::{Options, System};
use ezgb::cartridge::Cartridge;
use ezgb::frame::Frame;
use ezgb::machine::Machine;
use ezgb::romzip;
#[cfg(feature = "window")]
use std::path::PathBuf;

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
    let opts = Options::parse(std::env::args().skip(1))?;
    if opts.ui {
        #[cfg(feature = "window")]
        return ezgb::ui::app::run(opts.rom.as_deref().map(PathBuf::from));
        #[cfg(not(feature = "window"))]
        return Err("this build has no window support; rebuild with `--features window`".into());
    }
    let rom = match &opts.rom {
        Some(p) => p.clone(),
        None => return Err("no ROM given (--rom <PATH>)".to_string()),
    };
    let bytes = romzip::read(&rom)?;
    // A GBA image is refused by name: the Game Boy Advance core is not here
    // yet, and a 0x08000000 ARM branch word would otherwise fail as a "header
    // checksum" error that says nothing useful.
    if rom.extension().is_some_and(|e| e.eq_ignore_ascii_case("gba")) {
        return Err("Game Boy Advance images are not supported yet (--rom takes a .gb or .gbc file)".into());
    }
    let mut cart = Cartridge::from_image(&bytes)?;
    match opts.system {
        System::Dmg => cart.cgb = ezgb::cartridge::CgbSupport::DmgOnly,
        System::Cgb => cart.cgb = ezgb::cartridge::CgbSupport::CgbEnhanced,
        System::Auto => {}
    }
    if !opts.quiet {
        eprintln!(
            "ezgb: {} ({}, {} bytes SRAM{}, {} byte battery)",
            rom.display(),
            cart.title,
            cart.sram.len(),
            if cart.battery { ", battery-backed" } else { "" },
            cart.sram.len()
        );
    }

    let mut machine = Machine::new(cart);
    machine.reset();

    if let Some(path) = &opts.load_state {
        let data = std::fs::read(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        machine.load(&data)?;
        if !opts.quiet {
            eprintln!("ezgb: loaded state {}", path.display());
        }
    }

    if opts.window {
        let fps = opts.fps.unwrap_or(ezgb::pace::GB_FPS);
        ezgb::present::run_window(&mut machine, opts.frames, opts.scale, fps)?;
        return Ok(());
    }

    let frames = if opts.frames == 0 { 1 } else { opts.frames };
    for _ in 0..frames {
        machine.run_frame();
        if opts.wav.is_none() {
            machine.apu.drain_samples();
        }
    }

    if let Some(path) = &opts.wav {
        let samples = machine.apu.drain_samples();
        write_wav(path, &samples)?;
        if !opts.quiet {
            eprintln!("ezgb: wrote {} ({} samples)", path.display(), samples.len() / 2);
        }
    }

    if let Some(path) = &opts.dump {
        let frame = Frame::from_pixels(
            machine.frame_packed(),
            machine.frame_width(),
            machine.frames_run,
        );
        frame.write_png(path, opts.dump_scale)?;
        if !opts.quiet {
            eprintln!("ezgb: wrote {}", path.display());
        }
    }

    if let Some(path) = &opts.save_state {
        let state = machine.save();
        std::fs::write(path, &state)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        if !opts.quiet {
            eprintln!("ezgb: wrote state {} ({} bytes)", path.display(), state.len());
        }
    }

    if let Some(path) = &opts.save_ram {
        let sram = &machine.cart.sram;
        std::fs::write(path, sram)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        if !opts.quiet {
            eprintln!("ezgb: wrote {} ({} bytes)", path.display(), sram.len());
        }
    }

    if !machine.serial_out.is_empty() {
        // What a game sent down the link port, as text.
        let text = String::from_utf8_lossy(&machine.serial_out);
        if opts.quiet {
            print!("{text}");
        } else {
            eprintln!("ezgb: serial: {}", text.trim_end());
        }
    }
    if !opts.quiet {
        eprintln!("ezgb: {} frame(s) emulated", machine.frames_run);
    }
    Ok(())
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
