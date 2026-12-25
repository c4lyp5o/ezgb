//! `--window`: one game in a plain window, without the launcher. The default
//! build is GUI-free.

use crate::console::Console;
use crate::video::Filter;

/// Run `frames` frames in a window (0 = until it is closed), capped at `fps`
/// (0 = no cap), shown through `filter`.
#[cfg(feature = "window")]
pub fn run_window(game: &mut Console, frames: u64, scale: u32, fps: f64, filter: Filter) -> Result<(), String> {
    use crate::ui::app::keyboard_pad;
    use minifb::{Window, WindowOptions};

    let factor = scale.max(1) as usize;
    let (w, h) = game.size();
    let options = WindowOptions { resize: true, ..Default::default() };
    let title = format!("ezgb {}", env!("CARGO_PKG_VERSION"));
    let mut window =
        Window::new(&title, w * factor, h * factor, options).map_err(|e| format!("cannot open window: {e}"))?;
    window.set_target_fps(0);
    // Nobody hears it.
    game.set_capture(false);
    let mut scaler = crate::video::Scaler::new(filter);
    let mut pacer = crate::pace::Pacer::new(fps);
    let mut done = 0;
    while window.is_open() && (frames == 0 || done < frames) {
        pacer.wait();
        let due = pacer.due().min(if frames == 0 { 4 } else { frames - done });
        game.set_pad(keyboard_pad(&window));
        for _ in 0..due {
            game.run_frame();
        }
        pacer.ran(due);
        done += due;
        window
            .update_with_buffer(scaler.run(game.frame(), w, h, factor), w * factor, h * factor)
            .map_err(|e| format!("window update failed: {e}"))?;
    }
    Ok(())
}

#[cfg(not(feature = "window"))]
pub fn run_window(_: &mut Console, _: u64, _: u32, _: f64, _: Filter) -> Result<(), String> {
    Err("this build has no window support; rebuild with `--features window`".into())
}
