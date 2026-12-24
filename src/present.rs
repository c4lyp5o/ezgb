//! Optional window presenter. The default build is GUI-free.

#[cfg(feature = "window")]
use crate::frame::{HEIGHT, WIDTH};
use crate::machine::Machine;

/// Run `frames` frames in a window, capped at `fps` (0 = no cap).
pub fn run_window(
    machine: &mut Machine,
    frames: u64,
    scale: u32,
    fps: f64,
) -> Result<(), String> {
    #[cfg(feature = "window")]
    {
        use std::time::{Duration, Instant};
        let w = WIDTH * scale as usize;
        let h = HEIGHT * scale as usize;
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
            for y in 0..fh {
                for sy in 0..scale as usize {
                    let row = (y * scale as usize + sy) * w;
                    for x in 0..fw {
                        let p = packed[y * fw + x];
                        for sx in 0..scale as usize {
                            pixels[row + x * scale as usize + sx] = p;
                        }
                    }
                }
            }
            window
                .update_with_buffer(&pixels, w, h)
                .map_err(|e| format!("window update failed: {e}"))?;
        }
        Ok(())
    }
    #[cfg(not(feature = "window"))]
    {
        let _ = (machine, frames, scale, fps);
        Err("this build has no window support; rebuild with `--features window`".into())
    }
}
