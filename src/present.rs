//! Optional window presenter. The default build is GUI-free.

#[cfg(feature = "window")]
use crate::frame::{HEIGHT, WIDTH};
use crate::machine::Machine;
use crate::video::Filter;

/// Run `frames` frames in a window, capped at `fps` (0 = no cap), shown
/// through `filter`.
pub fn run_window(
    machine: &mut Machine,
    frames: u64,
    scale: u32,
    fps: f64,
    filter: Filter,
) -> Result<(), String> {
    #[cfg(feature = "window")]
    {
        use std::time::{Duration, Instant};
        let factor = scale as usize;
        let w = WIDTH * factor;
        let h = HEIGHT * factor;
        let mut window = minifb::Window::new(
            &format!("ezgb {}", env!("CARGO_PKG_VERSION")),
            w,
            h,
            minifb::WindowOptions {
                resize: true,
                scale: minifb::Scale::X1,
                ..Default::default()
            },
        )
        .map_err(|e| format!("cannot open window: {e}"))?;
        window.set_target_fps(0);

        let mut pixels = vec![0u32; w * h];
        let mut scaler = crate::video::Scaler::new(filter);
        let period = if fps > 0.0 { Some(Duration::from_secs_f64(1.0 / fps)) } else { None };
        let mut next = Instant::now();
        let mut done = 0u64;
        while window.is_open() && (frames == 0 || done < frames) {
            if let Some(p) = period {
                let now = Instant::now();
                if now < next {
                    std::thread::sleep(next - now);
                }
                next += p;
            }
            // Input: the keyboard onto the joypad bit layout.
            let mut pad = 0u8;
            for (key, bit) in [
                (minifb::Key::Z, crate::machine::button::B),
                (minifb::Key::X, crate::machine::button::A),
                (minifb::Key::RightShift, crate::machine::button::SELECT),
                (minifb::Key::Enter, crate::machine::button::START),
                (minifb::Key::Up, crate::machine::button::UP),
                (minifb::Key::Down, crate::machine::button::DOWN),
                (minifb::Key::Left, crate::machine::button::LEFT),
                (minifb::Key::Right, crate::machine::button::RIGHT),
            ] {
                if window.is_key_down(key) {
                    pad |= bit;
                }
            }
            machine.set_buttons(pad);
            machine.run_frame();
            done += 1;
            let packed = machine.frame();
            let fw = machine.frame_width();
            let fh = packed.len() / fw;
            if factor == 1 && filter == Filter::Nearest {
                pixels.copy_from_slice(&packed[..w * h]);
            } else {
                let out = scaler.run(packed, fw, fh, factor);
                pixels.copy_from_slice(&out[..w * h]);
            }
            window
                .update_with_buffer(&pixels, w, h)
                .map_err(|e| format!("window update failed: {e}"))?;
        }
        Ok(())
    }
    #[cfg(not(feature = "window"))]
    {
        let _ = (machine, frames, scale, fps, filter);
        Err("this build has no window support; rebuild with `--features window`".into())
    }
}
